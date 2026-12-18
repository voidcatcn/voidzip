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

use super::format::{
    BCJ2_HEADER_LEN, MAX_BLOCK_FILTERED_SIZE, MAX_BLOCK_RAW_SIZE, max_bcj2_filtered_size,
    read_uvarint_from_slice, write_uvarint,
};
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
    if raw_size == 0 || raw_size > MAX_BLOCK_FILTERED_SIZE {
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

/// Decode a legacy v1 merged BCJ2 payload. v1 stored no filtered payload size,
/// so every codec is decoded to its natural end under a conservative upper
/// bound and the BCJ2 length table is used to trim any trailing decoder
/// padding before the raw-CRC check in the caller.
pub(super) fn decode_bcj2_payload_legacy(
    codec: ArchiveCodec,
    stored: &[u8],
    raw_size: u64,
    options: &VzOptions,
    codec_prop: u8,
) -> Result<Vec<u8>> {
    if raw_size == 0 || raw_size > MAX_BLOCK_RAW_SIZE {
        return Err(ArchiveError::Vz("VZ BCJ2 源块大小超出允许范围".into()));
    }
    let limit_u64 = max_bcj2_filtered_size(raw_size)?;
    let limit = usize::try_from(limit_u64)
        .map_err(|_| ArchiveError::Vz("VZ BCJ2 过滤后大小超过平台限制".into()))?;

    let decoded = match codec {
        ArchiveCodec::Zstd => {
            let decoder =
                zstd::stream::read::Decoder::new(Cursor::new(stored)).map_err(|error| {
                    ArchiveError::Vz(format!("VZ Zstd 流式解压初始化失败：{error}"))
                })?;
            read_up_to_limit(decoder, limit, "Zstd", false)?
        }
        ArchiveCodec::Lzma => {
            let mut reader = LzmaReader::new_with_props(
                Cursor::new(stored),
                u64::MAX,
                codec_prop,
                options.dictionary_size_bytes(),
                None,
            )
            .map_err(|error| ArchiveError::Vz(format!("VZ LZMA 解压初始化失败：{error}")))?;
            reader.set_defer_errors(true);
            read_up_to_limit(reader, limit, "LZMA", true)?
        }
        ArchiveCodec::Lzma2 => {
            let dict_size = options.dictionary_size_bytes();
            let required_kb = lzma2_get_memory_usage(dict_size);
            let configured_kb = options.memory_mib.saturating_mul(1024);
            let mem_limit_kb = configured_kb.max(required_kb);
            let reader =
                Lzma2Reader::new_mem_limit(Cursor::new(stored), dict_size, mem_limit_kb, None)
                    .map_err(|error| {
                        ArchiveError::Vz(format!("VZ LZMA2 解压初始化失败：{error}"))
                    })?;
            read_up_to_limit(reader, limit, "LZMA2", false)?
        }
        ArchiveCodec::Deflate => {
            let decoder = DeflateDecoder::new(Cursor::new(stored));
            read_up_to_limit(decoder, limit, "DEFLATE", false)?
        }
        ArchiveCodec::Brotli => {
            let decoder = brotli::Decompressor::new(Cursor::new(stored), 4096);
            read_up_to_limit(decoder, limit, "Brotli", false)?
        }
        ArchiveCodec::Lz4 => {
            let decoded_len = lz4_block_uncompressed_size(stored, limit)?;
            let output = lz4_flex::block::decompress(stored, decoded_len)
                .map_err(|error| ArchiveError::Vz(format!("VZ LZ4 解压失败：{error}")))?;
            if output.len() != decoded_len {
                return Err(ArchiveError::Vz("VZ LZ4 解压输出长度异常".into()));
            }
            output
        }
        ArchiveCodec::Snappy => {
            let declared = snap::raw::decompress_len(stored)
                .map_err(|error| ArchiveError::Vz(format!("VZ Snappy 解压失败：{error}")))?;
            if declared > limit {
                return Err(ArchiveError::Vz(
                    "VZ Snappy 解压输出超出 BCJ2 安全上限".into(),
                ));
            }
            let mut output = vec![0_u8; declared];
            let written = snap::raw::Decoder::new()
                .decompress(stored, &mut output)
                .map_err(|error| ArchiveError::Vz(format!("VZ Snappy 解压失败：{error}")))?;
            if written != declared {
                return Err(ArchiveError::Vz("VZ Snappy 解压输出长度异常".into()));
            }
            output
        }
        ArchiveCodec::Ppmd => {
            let decoder = Ppmd7Decoder::new(
                Cursor::new(stored),
                u32::from(options.ppmd_order),
                ppmd_memory_bytes(options),
            )
            .map_err(|error| ArchiveError::Vz(format!("VZ PPMd 解压初始化失败：{error}")))?;
            read_up_to_limit(decoder, limit, "PPMd", true)?
        }
    };
    trim_legacy_bcj2_payload(decoded, raw_size, limit)
}

fn read_up_to_limit<R: Read>(
    mut reader: R,
    limit: usize,
    codec: &str,
    allow_terminal_error: bool,
) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut chunk = [0_u8; 64 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                let next_len = output
                    .len()
                    .checked_add(count)
                    .ok_or_else(|| ArchiveError::Vz(format!("VZ {codec} 解压输出长度溢出")))?;
                if next_len > limit {
                    return Err(ArchiveError::Vz(format!(
                        "VZ {codec} 解压输出超出 BCJ2 安全上限"
                    )));
                }
                output.extend_from_slice(&chunk[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) if allow_terminal_error && !output.is_empty() => break,
            Err(error) => {
                return Err(ArchiveError::Vz(format!("VZ {codec} 解压失败：{error}")));
            }
        }
    }
    Ok(output)
}

fn lz4_block_uncompressed_size(input: &[u8], limit: usize) -> Result<usize> {
    if input.is_empty() {
        return Err(ArchiveError::Vz("VZ LZ4 数据为空".into()));
    }
    let mut position = 0_usize;
    let mut output_size = 0_usize;
    loop {
        let token = *input
            .get(position)
            .ok_or_else(|| ArchiveError::Vz("VZ LZ4 序列头不完整".into()))?;
        position += 1;

        let mut literal_len = usize::from(token >> 4);
        if literal_len == 15 {
            loop {
                let byte = *input
                    .get(position)
                    .ok_or_else(|| ArchiveError::Vz("VZ LZ4 字面量长度不完整".into()))?;
                position += 1;
                literal_len = literal_len
                    .checked_add(usize::from(byte))
                    .ok_or_else(|| ArchiveError::Vz("VZ LZ4 字面量长度溢出".into()))?;
                if byte != 255 {
                    break;
                }
            }
        }
        output_size = output_size
            .checked_add(literal_len)
            .ok_or_else(|| ArchiveError::Vz("VZ LZ4 输出长度溢出".into()))?;
        if output_size > limit {
            return Err(ArchiveError::Vz("VZ LZ4 输出超出 BCJ2 安全上限".into()));
        }
        position = position
            .checked_add(literal_len)
            .ok_or_else(|| ArchiveError::Vz("VZ LZ4 字面量偏移溢出".into()))?;
        if position > input.len() {
            return Err(ArchiveError::Vz("VZ LZ4 字面量被截断".into()));
        }
        if position == input.len() {
            return Ok(output_size);
        }

        let offset_bytes = input
            .get(position..position + 2)
            .ok_or_else(|| ArchiveError::Vz("VZ LZ4 匹配偏移不完整".into()))?;
        position += 2;
        let offset = u16::from_le_bytes([offset_bytes[0], offset_bytes[1]]) as usize;
        if offset == 0 || offset > output_size {
            return Err(ArchiveError::Vz("VZ LZ4 匹配偏移无效".into()));
        }

        let mut match_len = usize::from(token & 0x0F) + 4;
        if token & 0x0F == 15 {
            loop {
                let byte = *input
                    .get(position)
                    .ok_or_else(|| ArchiveError::Vz("VZ LZ4 匹配长度不完整".into()))?;
                position += 1;
                match_len = match_len
                    .checked_add(usize::from(byte))
                    .ok_or_else(|| ArchiveError::Vz("VZ LZ4 匹配长度溢出".into()))?;
                if byte != 255 {
                    break;
                }
            }
        }
        output_size = output_size
            .checked_add(match_len)
            .ok_or_else(|| ArchiveError::Vz("VZ LZ4 输出长度溢出".into()))?;
        if output_size > limit {
            return Err(ArchiveError::Vz("VZ LZ4 输出超出 BCJ2 安全上限".into()));
        }
    }
}

fn trim_legacy_bcj2_payload(mut data: Vec<u8>, raw_size: u64, limit: usize) -> Result<Vec<u8>> {
    let header_len = BCJ2_HEADER_LEN as usize;
    if data.len() < header_len {
        return Err(ArchiveError::Vz("VZ v1 合并 BCJ2 载荷头不完整".into()));
    }
    let mut lengths = [0_u64; 4];
    for (index, length) in lengths.iter_mut().enumerate() {
        let start = index * 8;
        *length = u64::from_le_bytes(data[start..start + 8].try_into().unwrap());
    }
    let raw_streams = lengths[..3]
        .iter()
        .try_fold(0_u64, |total, length| total.checked_add(*length))
        .ok_or_else(|| ArchiveError::Vz("VZ v1 BCJ2 原始分流长度溢出".into()))?;
    if raw_streams != raw_size {
        return Err(ArchiveError::Vz(
            "VZ v1 BCJ2 前三路原始分流长度与块大小不一致".into(),
        ));
    }
    let body_len = lengths
        .iter()
        .try_fold(0_u64, |total, length| total.checked_add(*length))
        .ok_or_else(|| ArchiveError::Vz("VZ v1 BCJ2 四路分流长度溢出".into()))?;
    let filtered_len = BCJ2_HEADER_LEN
        .checked_add(body_len)
        .ok_or_else(|| ArchiveError::Vz("VZ v1 BCJ2 过滤后长度溢出".into()))?;
    let filtered_len = usize::try_from(filtered_len)
        .map_err(|_| ArchiveError::Vz("VZ v1 BCJ2 过滤后长度超过平台限制".into()))?;
    if filtered_len > limit {
        return Err(ArchiveError::Vz("VZ v1 BCJ2 过滤后大小超出安全上限".into()));
    }
    if data.len() < filtered_len {
        return Err(ArchiveError::Vz("VZ v1 合并 BCJ2 载荷被截断".into()));
    }
    data.truncate(filtered_len);
    Ok(data)
}

/// Compress the four BCJ2 streams independently and pack them into one VZ
/// block payload. The shared limit is checked between streams and before the
/// final packed buffer is accepted.
pub(super) fn encode_bcj2_split_with_limit(
    codec: ArchiveCodec,
    streams: &[Vec<u8>],
    options: &VzOptions,
    intra_workers: usize,
    limit: Arc<AtomicUsize>,
) -> Result<EncodeOutcome> {
    if streams.len() != 4 {
        return Err(ArchiveError::Vz("VZ BCJ2 分流数量必须为 4".into()));
    }
    let mut encoded = Vec::with_capacity(4);
    let mut encoded_total = 0_usize;
    let mut codec_prop = 0_u8;
    let mut have_prop = false;

    for stream in streams {
        if stream.is_empty() {
            encoded.push(Vec::new());
            continue;
        }
        let current_limit = limit.load(Ordering::Acquire);
        if encoded_total >= current_limit {
            return Ok(EncodeOutcome::Cancelled);
        }
        let local_limit = current_limit - encoded_total;
        let local = Arc::new(AtomicUsize::new(local_limit));
        match encode_with_limit(codec, stream, options, intra_workers, local)? {
            EncodeOutcome::Finished {
                bytes,
                codec_prop: prop,
            } => {
                if have_prop && prop != codec_prop {
                    return Err(ArchiveError::Vz("VZ BCJ2 分流编码属性不一致".into()));
                }
                if !have_prop {
                    codec_prop = prop;
                    have_prop = true;
                }
                encoded_total = encoded_total
                    .checked_add(bytes.len())
                    .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 编码总长度溢出".into()))?;
                encoded.push(bytes);
            }
            EncodeOutcome::Cancelled => return Ok(EncodeOutcome::Cancelled),
        }
    }

    let mut payload = Vec::with_capacity(encoded_total.saturating_add(80));
    for stream in streams {
        write_uvarint(&mut payload, stream.len() as u64);
    }
    for bytes in &encoded {
        write_uvarint(&mut payload, bytes.len() as u64);
    }
    for bytes in &encoded {
        payload.extend_from_slice(bytes);
    }
    if payload.len() >= limit.load(Ordering::Acquire) {
        return Ok(EncodeOutcome::Cancelled);
    }
    Ok(EncodeOutcome::Finished {
        bytes: payload,
        codec_prop,
    })
}

/// Decode a v2 split BCJ2 payload into its four independently decompressed
/// streams. Raw stream lengths are checked against `raw_size` and compressed
/// lengths must consume the stored payload exactly.
pub(super) fn decode_bcj2_split_streams(
    codec: ArchiveCodec,
    stored: &[u8],
    raw_size: u64,
    options: &VzOptions,
    codec_prop: u8,
) -> Result<[Vec<u8>; 4]> {
    let mut position = 0_usize;
    let mut raw_lengths = [0_u64; 4];
    let mut raw_streams = 0_u64;
    let mut raw_total = 0_u64;
    for (index, length) in raw_lengths.iter_mut().enumerate() {
        *length = read_uvarint_from_slice(stored, &mut position)?;
        raw_total = raw_total
            .checked_add(*length)
            .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 原始分流总长度溢出".into()))?;
        if index < 3 {
            raw_streams = raw_streams
                .checked_add(*length)
                .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 前三路原始分流长度溢出".into()))?;
        }
    }
    if raw_streams != raw_size {
        return Err(ArchiveError::Vz(
            "VZ BCJ2 前三路原始分流长度与块大小不一致".into(),
        ));
    }
    let max_expanded = max_bcj2_filtered_size(raw_size)?;
    if raw_total > max_expanded {
        return Err(ArchiveError::Vz(
            "VZ BCJ2 原始分流总长度超出安全上限".into(),
        ));
    }
    let mut packed_lengths = [0_usize; 4];
    let mut packed_total = 0_usize;
    for length in &mut packed_lengths {
        let value = usize::try_from(read_uvarint_from_slice(stored, &mut position)?)
            .map_err(|_| ArchiveError::Vz("VZ BCJ2 压缩分流长度超出平台限制".into()))?;
        *length = value;
        packed_total = packed_total
            .checked_add(value)
            .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 压缩分流总长度溢出".into()))?;
    }
    let end = position
        .checked_add(packed_total)
        .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 载荷偏移溢出".into()))?;
    if end != stored.len() {
        return Err(ArchiveError::Vz("VZ BCJ2 分流载荷长度不匹配".into()));
    }

    let mut streams = Vec::with_capacity(4);
    for (index, packed_length) in packed_lengths.into_iter().enumerate() {
        let start = position;
        let end = position
            .checked_add(packed_length)
            .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 分流偏移溢出".into()))?;
        let slice = &stored[start..end];
        position = end;
        let raw_length = raw_lengths[index];
        if raw_length == 0 {
            if !slice.is_empty() {
                return Err(ArchiveError::Vz("VZ BCJ2 空分流包含压缩数据".into()));
            }
            streams.push(Vec::new());
        } else {
            streams.push(decode(codec, slice, raw_length, options, codec_prop)?);
        }
    }
    streams
        .try_into()
        .map_err(|_| ArchiveError::Vz("VZ BCJ2 分流解码数量异常".into()))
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
    fn legacy_merged_bcj2_payload_round_trips_for_every_codec() {
        let input: Vec<u8> = (0..32_768_u32)
            .flat_map(|index| {
                let mut bytes = Vec::with_capacity(8);
                bytes.push(0x90);
                bytes.push(0xE8);
                bytes.extend_from_slice(&(index.wrapping_mul(37)).to_le_bytes());
                bytes.push(0x0F);
                bytes.push(0x84);
                bytes
            })
            .collect();
        let payload = super::super::filter::encode_bcj2(&input).unwrap();
        assert!(payload.len() > input.len());
        let options = VzOptions {
            compression_level: 1,
            dictionary_size_mib: 1,
            memory_mib: 256,
            ppmd_order: 6,
            ..VzOptions::default()
        }
        .normalized();

        for codec in ArchiveCodec::ALL {
            let (encoded, prop) = encode_unlimited(codec, &payload, &options).unwrap();
            let exact = decode(codec, &encoded, payload.len() as u64, &options, prop).unwrap();
            assert_eq!(exact, payload, "{codec:?} v2 exact payload failed");
            let legacy =
                decode_bcj2_payload_legacy(codec, &encoded, input.len() as u64, &options, prop)
                    .unwrap();
            assert_eq!(legacy, payload, "{codec:?} legacy payload failed");
            assert_eq!(
                super::super::filter::decode_bcj2(&legacy, input.len() as u64).unwrap(),
                input,
                "{codec:?} legacy BCJ2 inverse failed"
            );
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
