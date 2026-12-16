//! VZ codec adapters.
//!
//! All block codecs operate on in-memory blocks. Zstd uses the native C
//! implementation, DEFLATE uses the `zlib-rs` backend, while LZMA/LZMA2,
//! Brotli, LZ4, Snappy and PPMd use Rust implementations.
//!
//! In automatic codec selection every candidate shares a byte limit equal to
//! the smallest compressed size found so far. Streaming codecs write through
//! [`LimitedWriter`], which terminates the candidate as soon as its output
//! reaches the shared limit. Multithreaded LZMA2 also receives the same
//! cancellation flag so its active work units stop promptly.

use std::io::{self, Cursor, Read, Write};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use brotli::CompressorWriter;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use lzma_rust2::{
    Lzma2Options, Lzma2Reader, Lzma2Writer, Lzma2WriterMt, LzmaOptions, LzmaReader, LzmaWriter,
    MfType, lzma2_get_memory_usage,
};
use ppmd_rust::{Ppmd7Decoder, Ppmd7Encoder};

use super::format::MAX_BLOCK_RAW_SIZE;
use super::options::{ArchiveCodec, VzOptions};
use crate::archive::{ArchiveError, Result};

/// Result of one bounded codec candidate.
pub(super) enum EncodeOutcome {
    Finished { bytes: Vec<u8>, codec_prop: u8 },
    Cancelled,
}

/// Compress one block candidate and stop as soon as its output reaches the
/// shared best-size limit. A candidate that cannot beat `limit` returns
/// `Cancelled` instead of an error.
pub(super) fn encode_with_limit(
    codec: ArchiveCodec,
    data: &[u8],
    options: &VzOptions,
    intra_workers: usize,
    limit: Arc<AtomicUsize>,
) -> Result<EncodeOutcome> {
    if codec == ArchiveCodec::Lz4 {
        return encode_lz4_limited(data, limit);
    }
    if codec == ArchiveCodec::Snappy {
        return encode_snappy_limited(data, limit);
    }

    let cancelled = Arc::new(AtomicBool::new(false));
    let writer = LimitedWriter::new(Arc::clone(&limit), Arc::clone(&cancelled));
    let encoded: io::Result<(LimitedWriter, u8)> = match codec {
        ArchiveCodec::Zstd => encode_zstd(data, options, intra_workers, writer).map(|out| (out, 0)),
        ArchiveCodec::Lzma => encode_lzma(data, options, writer),
        ArchiveCodec::Lzma2 => {
            encode_lzma2(data, options, intra_workers, writer, Arc::clone(&cancelled))
                .map(|out| (out, 0))
        }
        ArchiveCodec::Deflate => encode_deflate(data, options, writer).map(|out| (out, 0)),
        ArchiveCodec::Brotli => encode_brotli(data, options, writer).map(|out| (out, 0)),
        ArchiveCodec::Ppmd => encode_ppmd(data, options, writer).map(|out| (out, 0)),
        ArchiveCodec::Lz4 | ArchiveCodec::Snappy => unreachable!("handled before streaming setup"),
    };

    match encoded {
        Ok((writer, codec_prop)) => {
            if cancelled.load(Ordering::Acquire) || writer.len() >= limit.load(Ordering::Acquire) {
                Ok(EncodeOutcome::Cancelled)
            } else {
                Ok(EncodeOutcome::Finished {
                    bytes: writer.into_inner(),
                    codec_prop,
                })
            }
        }
        Err(_) if cancelled.load(Ordering::Acquire) => Ok(EncodeOutcome::Cancelled),
        Err(error) => Err(ArchiveError::Vz(format!(
            "VZ {} 压缩失败：{error}",
            codec.label()
        ))),
    }
}

pub fn decode(
    codec: ArchiveCodec,
    stored: &[u8],
    raw_size: u64,
    options: &VzOptions,
    codec_prop: u8,
) -> Result<Vec<u8>> {
    if raw_size == 0 || raw_size > MAX_BLOCK_RAW_SIZE {
        return Err(ArchiveError::Vz("VZ 块解压目标大小无效".into()));
    }
    let expected =
        usize::try_from(raw_size).map_err(|_| ArchiveError::Vz("VZ 块大小超过平台限制".into()))?;
    let output = match codec {
        ArchiveCodec::Zstd => zstd::bulk::decompress(stored, expected)
            .map_err(|error| ArchiveError::Vz(format!("VZ Zstd 解压失败：{error}")))?,
        ArchiveCodec::Lzma => decode_lzma(stored, raw_size, options, codec_prop)?,
        ArchiveCodec::Lzma2 => decode_lzma2(stored, raw_size, options)?,
        ArchiveCodec::Deflate => {
            let decoder = DeflateDecoder::new(Cursor::new(stored));
            read_limited(decoder, expected, "DEFLATE")?
        }
        ArchiveCodec::Brotli => {
            let decoder = brotli::Decompressor::new(Cursor::new(stored), 4096);
            read_limited(decoder, expected, "Brotli")?
        }
        ArchiveCodec::Lz4 => lz4_flex::block::decompress(stored, expected)
            .map_err(|error| ArchiveError::Vz(format!("VZ LZ4 解压失败：{error}")))?,
        ArchiveCodec::Snappy => decode_snappy(stored, expected)?,
        ArchiveCodec::Ppmd => decode_ppmd(stored, raw_size, options)?,
    };
    if output.len() != expected {
        return Err(ArchiveError::Vz(format!(
            "VZ {} 解压输出长度与块声明不一致",
            codec.label()
        )));
    }
    Ok(output)
}

const LIMIT_CHECK_BYTES: usize = 16 * 1024;

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
    next_limit_check: usize,
}

impl LimitedWriter {
    fn new(limit: Arc<AtomicUsize>, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            cancelled,
            next_limit_check: 0,
        }
    }

    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }

    fn cancel(&mut self) -> io::Error {
        self.cancelled.store(true, Ordering::Release);
        io::Error::other("VZ codec candidate reached the current best size")
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Brotli and LZMA emit millions of tiny writes. Checking the shared
        // atomic on every one of them roughly doubles their runtime, so the
        // fast path writes until a 16 KiB checkpoint; large writes still check
        // immediately. Cancellation stays within one checkpoint granularity.
        if buf.len() < LIMIT_CHECK_BYTES && self.bytes.len() < self.next_limit_check {
            self.bytes.extend_from_slice(buf);
            return Ok(buf.len());
        }

        let Some(next_len) = self.bytes.len().checked_add(buf.len()) else {
            return Err(self.cancel());
        };
        if next_len >= self.limit.load(Ordering::Acquire) {
            return Err(self.cancel());
        }
        self.bytes.extend_from_slice(buf);
        self.next_limit_check = next_len.saturating_add(LIMIT_CHECK_BYTES);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_lz4_limited(data: &[u8], limit: Arc<AtomicUsize>) -> Result<EncodeOutcome> {
    // lz4_flex requires a full worst-case destination even when the actual
    // compressed block is smaller, so this fast codec checks the shared limit
    // immediately after finishing instead of pre-sizing the buffer to it.
    let maximum = lz4_flex::block::get_maximum_output_size(data.len()).max(1);
    let mut output = vec![0_u8; maximum];
    match lz4_flex::block::compress_into(data, &mut output) {
        Ok(written) => {
            if written >= limit.load(Ordering::Acquire) {
                Ok(EncodeOutcome::Cancelled)
            } else {
                output.truncate(written);
                Ok(EncodeOutcome::Finished {
                    bytes: output,
                    codec_prop: 0,
                })
            }
        }
        Err(lz4_flex::block::CompressError::OutputTooSmall) => Ok(EncodeOutcome::Cancelled),
        Err(error) => Err(ArchiveError::Vz(format!("VZ LZ4 压缩失败：{error}"))),
    }
}

fn encode_snappy_limited(data: &[u8], limit: Arc<AtomicUsize>) -> Result<EncodeOutcome> {
    let maximum = snap::raw::max_compress_len(data.len());
    if maximum == 0 {
        return Ok(EncodeOutcome::Cancelled);
    }
    let mut output = vec![0_u8; maximum];
    let written = snap::raw::Encoder::new()
        .compress(data, &mut output)
        .map_err(|error| ArchiveError::Vz(format!("VZ Snappy 压缩失败：{error}")))?;
    if written >= limit.load(Ordering::Acquire) {
        return Ok(EncodeOutcome::Cancelled);
    }
    output.truncate(written);
    Ok(EncodeOutcome::Finished {
        bytes: output,
        codec_prop: 0,
    })
}

fn lzma_options(options: &VzOptions) -> LzmaOptions {
    let level = u32::from(options.compression_level);
    let mut lzma = LzmaOptions::with_preset(level);
    lzma.dict_size = options.dictionary_size_bytes();
    lzma.lc = u32::from(options.lzma_lc);
    lzma.lp = u32::from(options.lzma_lp);
    lzma.pb = u32::from(options.lzma_pb);
    lzma.mf = if options.bt4 {
        MfType::Bt4
    } else {
        MfType::Hc4
    };
    lzma
}

fn encode_lzma(
    data: &[u8],
    options: &VzOptions,
    output: LimitedWriter,
) -> io::Result<(LimitedWriter, u8)> {
    let lzma = lzma_options(options);
    let prop = lzma.get_props();
    let mut writer = LzmaWriter::new_no_header(output, &lzma, false)?;
    writer.write_all(data)?;
    Ok((writer.finish()?, prop))
}

fn decode_lzma(
    stored: &[u8],
    raw_size: u64,
    options: &VzOptions,
    codec_prop: u8,
) -> Result<Vec<u8>> {
    let expected = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ LZMA 输出长度超过平台限制".into()))?;
    let reader = LzmaReader::new_with_props(
        Cursor::new(stored),
        raw_size,
        codec_prop,
        options.dictionary_size_bytes(),
        None,
    )
    .map_err(|error| ArchiveError::Vz(format!("VZ LZMA 解压初始化失败：{error}")))?;
    read_limited(reader, expected, "LZMA")
}

fn encode_lzma2(
    data: &[u8],
    options: &VzOptions,
    intra_workers: usize,
    output: LimitedWriter,
    cancelled: Arc<AtomicBool>,
) -> io::Result<LimitedWriter> {
    let mut lzma2 = Lzma2Options::with_preset(u32::from(options.compression_level));
    lzma2.lzma_options = lzma_options(options);
    let dict_size = usize::try_from(options.dictionary_size_bytes()).unwrap_or(usize::MAX);
    if intra_workers > 1 && data.len() > dict_size.saturating_mul(2) {
        let workers = intra_workers.clamp(2, 256) as u32;
        let chunk_size = (data.len() / workers as usize)
            .max(dict_size)
            .max(64 * 1024) as u64;
        lzma2.set_chunk_size(NonZeroU64::new(chunk_size));
        let mut writer = Lzma2WriterMt::new(output, lzma2, workers)?;
        writer.set_cancellation(cancelled)?;
        writer.write_all(data)?;
        writer.finish()
    } else {
        let mut writer = Lzma2Writer::new(output, lzma2);
        writer.write_all(data)?;
        writer.finish()
    }
}

fn decode_lzma2(stored: &[u8], raw_size: u64, options: &VzOptions) -> Result<Vec<u8>> {
    let expected = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ LZMA2 输出长度超过平台限制".into()))?;
    let dict_size = options.dictionary_size_bytes();
    let required_kb = lzma2_get_memory_usage(dict_size);
    let configured_kb = options.memory_mib.saturating_mul(1024);
    let mem_limit_kb = configured_kb.max(required_kb);
    let reader = Lzma2Reader::new_mem_limit(Cursor::new(stored), dict_size, mem_limit_kb, None)
        .map_err(|error| ArchiveError::Vz(format!("VZ LZMA2 解压初始化失败：{error}")))?;
    read_limited(reader, expected, "LZMA2")
}

fn encode_deflate(
    data: &[u8],
    options: &VzOptions,
    output: LimitedWriter,
) -> io::Result<LimitedWriter> {
    let mut encoder = DeflateEncoder::new(
        output,
        Compression::new(u32::from(options.compression_level)),
    );
    encoder.write_all(data)?;
    encoder.finish()
}

fn encode_brotli(
    data: &[u8],
    options: &VzOptions,
    output: LimitedWriter,
) -> io::Result<LimitedWriter> {
    let quality = match options.compression_level {
        0 => 0,
        1 => 1,
        2 => 2,
        3 => 4,
        4 => 6,
        5 => 8,
        6 => 9,
        7 => 10,
        8 => 10,
        _ => 11,
    };
    let mut writer = CompressorWriter::new(output, 4096, quality, u32::from(options.brotli_lgwin));
    writer.write_all(data)?;
    writer.finish()
}

fn encode_zstd(
    data: &[u8],
    options: &VzOptions,
    intra_workers: usize,
    output: LimitedWriter,
) -> io::Result<LimitedWriter> {
    let level = match options.compression_level {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 5,
        4 => 7,
        5 => 9,
        6 => 12,
        7 => 15,
        8 => 18,
        _ => 22,
    };
    let mut encoder = zstd::stream::write::Encoder::new(output, level)?;
    encoder.set_pledged_src_size(Some(data.len() as u64))?;
    encoder.set_parameter(zstd::zstd_safe::CParameter::WindowLog(u32::from(
        options.zstd_window_log,
    )))?;
    if intra_workers > 1 && data.len() >= 1024 * 1024 {
        encoder.multithread(intra_workers.clamp(2, 256) as u32)?;
    }
    encoder.write_all(data)?;
    encoder.finish()
}

fn encode_ppmd(
    data: &[u8],
    options: &VzOptions,
    output: LimitedWriter,
) -> io::Result<LimitedWriter> {
    let order = u32::from(options.ppmd_order);
    let memory = ppmd_memory_bytes(options);
    let mut encoder = Ppmd7Encoder::new(output, order, memory)
        .map_err(|error| io::Error::other(format!("PPMd 初始化失败：{error}")))?;
    encoder.write_all(data)?;
    encoder.finish(false)
}

fn decode_ppmd(stored: &[u8], raw_size: u64, options: &VzOptions) -> Result<Vec<u8>> {
    let expected = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ PPMd 输出长度超过平台限制".into()))?;
    let decoder = Ppmd7Decoder::new(
        Cursor::new(stored),
        u32::from(options.ppmd_order),
        ppmd_memory_bytes(options),
    )
    .map_err(|error| ArchiveError::Vz(format!("VZ PPMd 解压初始化失败：{error}")))?;
    read_limited(decoder, expected, "PPMd")
}

fn decode_snappy(stored: &[u8], expected: usize) -> Result<Vec<u8>> {
    let declared = snap::raw::decompress_len(stored)
        .map_err(|error| ArchiveError::Vz(format!("VZ Snappy 解压失败：{error}")))?;
    if declared != expected {
        return Err(ArchiveError::Vz(
            "VZ Snappy 声明输出长度与块大小不一致".into(),
        ));
    }
    let mut output = vec![0_u8; expected];
    let written = snap::raw::Decoder::new()
        .decompress(stored, &mut output)
        .map_err(|error| ArchiveError::Vz(format!("VZ Snappy 解压失败：{error}")))?;
    if written != expected {
        return Err(ArchiveError::Vz(
            "VZ Snappy 解压输出长度与块声明不一致".into(),
        ));
    }
    Ok(output)
}

fn ppmd_memory_bytes(options: &VzOptions) -> u32 {
    options.dictionary_size_bytes().max(2048)
}

fn read_limited<R: Read>(mut reader: R, expected: usize, codec: &str) -> Result<Vec<u8>> {
    let mut output = vec![0_u8; expected];
    reader.read_exact(&mut output).map_err(|error| {
        ArchiveError::Vz(format!("VZ {codec} 解压输出长度与块声明不一致：{error}"))
    })?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_unlimited(
        codec: ArchiveCodec,
        data: &[u8],
        options: &VzOptions,
    ) -> Result<(Vec<u8>, u8)> {
        let limit = Arc::new(AtomicUsize::new(usize::MAX));
        match encode_with_limit(codec, data, options, 1, limit)? {
            EncodeOutcome::Finished { bytes, codec_prop } => Ok((bytes, codec_prop)),
            EncodeOutcome::Cancelled => Err(ArchiveError::Vz("unexpected cancellation".into())),
        }
    }

    fn sample_bytes() -> Vec<u8> {
        let mut data = Vec::new();
        for index in 0..1024_u32 {
            data.extend_from_slice(format!("voidzip-{index:04}-压缩测试\n").as_bytes());
        }
        data
    }

    #[test]
    fn codecs_round_trip_small_and_mixed_sizes() {
        let options = VzOptions {
            compression_level: 1,
            dictionary_size_mib: 1,
            ppmd_order: 6,
            ..VzOptions::default()
        }
        .normalized();
        for size in [1_usize, 2, 7, 31, 255, 4096, 65_537] {
            let input: Vec<u8> = (0..size)
                .map(|index| ((index * 31 + index / 7) % 251) as u8)
                .collect();
            for codec in ArchiveCodec::ALL {
                let (encoded, prop) = encode_unlimited(codec, &input, &options).unwrap();
                let decoded = decode(codec, &encoded, input.len() as u64, &options, prop).unwrap();
                assert_eq!(decoded, input, "{codec:?} failed at size {size}");
            }
        }
    }

    #[test]
    fn every_codec_round_trips() {
        let input = sample_bytes();
        let options = VzOptions {
            compression_level: 3,
            dictionary_size_mib: 1,
            ppmd_order: 6,
            ..VzOptions::default()
        }
        .normalized();
        for codec in ArchiveCodec::ALL {
            let (encoded, prop) = encode_unlimited(codec, &input, &options).unwrap();
            let decoded = decode(codec, &encoded, input.len() as u64, &options, prop).unwrap();
            assert_eq!(decoded, input, "{codec:?} round trip failed");
        }
    }

    #[test]
    fn every_codec_succeeds_below_the_input_size_limit() {
        let input = b"voidzip limited writer round trip ".repeat(1024);
        let options = VzOptions {
            compression_level: 3,
            dictionary_size_mib: 1,
            ppmd_order: 6,
            ..VzOptions::default()
        }
        .normalized();
        for codec in ArchiveCodec::ALL {
            let limit = Arc::new(AtomicUsize::new(input.len()));
            match encode_with_limit(codec, &input, &options, 1, limit).unwrap() {
                EncodeOutcome::Finished { bytes, codec_prop } => {
                    assert!(bytes.len() < input.len(), "{codec:?} did not beat raw size");
                    let decoded =
                        decode(codec, &bytes, input.len() as u64, &options, codec_prop).unwrap();
                    assert_eq!(decoded, input, "{codec:?} limited round trip failed");
                }
                EncodeOutcome::Cancelled => {
                    panic!("{codec:?} was cancelled despite beating the input size");
                }
            }
        }
    }
    #[test]
    fn every_codec_is_cancelled_at_a_tiny_limit() {
        let input = vec![b'A'; 64 * 1024];
        let options = VzOptions {
            compression_level: 3,
            dictionary_size_mib: 1,
            ppmd_order: 6,
            ..VzOptions::default()
        }
        .normalized();
        for codec in ArchiveCodec::ALL {
            let limit = Arc::new(AtomicUsize::new(8));
            let outcome = encode_with_limit(codec, &input, &options, 1, limit).unwrap();
            assert!(
                matches!(outcome, EncodeOutcome::Cancelled),
                "{codec:?} should stop when the shared limit is reached"
            );
        }
    }

    #[test]
    fn high_lzma_level_keeps_the_preset_search_budget() {
        let options = VzOptions {
            compression_level: 9,
            ..VzOptions::default()
        }
        .normalized();
        assert_eq!(
            lzma_options(&options).nice_len,
            LzmaOptions::with_preset(9).nice_len
        );
    }
}
