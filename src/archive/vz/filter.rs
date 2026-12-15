//! Reversible VZ prefilters and content detection.

use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use lzma_rust2::filter::bcj2::{Bcj2Options, Bcj2Reader, Bcj2Writer};
use lzma_rust2::filter::delta::{DeltaReader, DeltaWriter};

use crate::archive::{ArchiveError, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockHints {
    pub executable: bool,
    pub media: bool,
}

impl BlockHints {
    pub const fn merge(self, other: Self) -> Self {
        Self {
            executable: self.executable || other.executable,
            media: self.media || other.media,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilterFlags {
    pub bcj2: bool,
    pub delta: bool,
}

impl FilterFlags {
    pub const NONE: Self = Self {
        bcj2: false,
        delta: false,
    };
    pub const BCJ2: Self = Self {
        bcj2: true,
        delta: false,
    };
    pub const DELTA: Self = Self {
        bcj2: false,
        delta: true,
    };

    pub const fn is_none(self) -> bool {
        !self.bcj2 && !self.delta
    }
}

pub fn detect_file_hints(path: &Path) -> BlockHints {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase);
    let extension = extension.as_deref();

    let executable_ext = matches!(
        extension,
        Some("exe" | "dll" | "sys" | "so" | "dylib" | "elf" | "com" | "scr" | "ocx")
    );
    let media_ext = matches!(
        extension,
        Some(
            "wav"
                | "mp3"
                | "flac"
                | "ogg"
                | "oga"
                | "opus"
                | "m4a"
                | "aac"
                | "wma"
                | "mp4"
                | "m4v"
                | "mkv"
                | "mov"
                | "avi"
                | "webm"
                | "mpg"
                | "mpeg"
                | "ts"
        )
    );

    let mut prefix = [0_u8; 16];
    let read = File::open(path)
        .and_then(|mut file| file.read(&mut prefix))
        .unwrap_or(0);
    let bytes = &prefix[..read];

    let executable_magic = bytes.starts_with(b"MZ")
        || bytes.starts_with(b"\x7FELF")
        || [
            [0xFE, 0xED, 0xFA, 0xCE],
            [0xCE, 0xFA, 0xED, 0xFE],
            [0xFE, 0xED, 0xFA, 0xCF],
            [0xCF, 0xFA, 0xED, 0xFE],
            [0xCA, 0xFE, 0xBA, 0xBE],
            [0xBE, 0xBA, 0xFE, 0xCA],
        ]
        .iter()
        .any(|magic| bytes.starts_with(magic));

    let media_magic = bytes.starts_with(b"fLaC")
        || bytes.starts_with(b"OggS")
        || bytes.starts_with(b"ID3")
        || bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || (bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE")
        || (bytes.len() >= 8 && &bytes[4..8] == b"ftyp")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0);

    BlockHints {
        executable: executable_ext || executable_magic,
        media: media_ext || media_magic,
    }
}

pub fn filter_candidates(
    options: &super::options::VzOptions,
    hints: BlockHints,
) -> Vec<FilterFlags> {
    let mut candidates = vec![FilterFlags::NONE];
    let bcj2 = options.bcj2_auto && hints.executable;
    let delta = options.delta_auto && hints.media;
    if bcj2 {
        candidates.push(FilterFlags::BCJ2);
    }
    if delta {
        candidates.push(FilterFlags::DELTA);
    }
    if bcj2 && delta {
        candidates.push(FilterFlags {
            bcj2: true,
            delta: true,
        });
    }
    candidates
}

/// Apply filters in fixed forward order: Delta, then BCJ2.
pub fn apply_filters(data: &[u8], flags: FilterFlags, delta_distance: u16) -> Result<Vec<u8>> {
    if !flags.delta && !flags.bcj2 {
        return Ok(data.to_vec());
    }
    let mut filtered = if flags.delta {
        delta_encode(data, usize::from(delta_distance))?
    } else {
        data.to_vec()
    };
    if flags.bcj2 {
        filtered = encode_bcj2(&filtered)?;
    }
    Ok(filtered)
}

/// Undo filters in reverse order: BCJ2 first, then Delta.
pub fn undo_filters(
    mut data: Vec<u8>,
    raw_size: u64,
    flags: FilterFlags,
    delta_distance: u16,
) -> Result<Vec<u8>> {
    let expected = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ 过滤后数据超过平台大小限制".into()))?;
    if flags.bcj2 {
        data = decode_bcj2(&data, raw_size)?;
    }
    if flags.delta {
        data = delta_decode(&data, usize::from(delta_distance))?;
    }
    if data.len() != expected {
        return Err(ArchiveError::Vz(
            "VZ 过滤器逆变换后的长度与块声明不一致".into(),
        ));
    }
    Ok(data)
}

pub fn delta_encode(data: &[u8], distance: usize) -> Result<Vec<u8>> {
    let mut writer = DeltaWriter::new(Vec::with_capacity(data.len()), distance);
    writer.write_all(data)?;
    Ok(writer.into_inner())
}

pub fn delta_decode(data: &[u8], distance: usize) -> Result<Vec<u8>> {
    let mut reader = DeltaReader::new(Cursor::new(data), distance);
    let mut output = Vec::with_capacity(data.len());
    reader.read_to_end(&mut output)?;
    if output.len() != data.len() {
        return Err(ArchiveError::Vz("VZ Delta 解码长度异常".into()));
    }
    Ok(output)
}

pub fn encode_bcj2(data: &[u8]) -> Result<Vec<u8>> {
    let outputs = std::array::from_fn(|_| Vec::<u8>::new());
    let options = Bcj2Options {
        uncompressed_size: Some(
            u64::try_from(data.len())
                .map_err(|_| ArchiveError::Vz("VZ BCJ2 输入长度超过平台限制".into()))?,
        ),
        relative_limit: Bcj2Options::RELATIVE_LIMIT_DEFAULT,
    };
    let mut writer = Bcj2Writer::new(outputs, &options)
        .map_err(|error| ArchiveError::Vz(format!("VZ BCJ2 初始化失败：{error}")))?;
    writer.write_all(data)?;
    let streams = writer
        .finish()
        .map_err(|error| ArchiveError::Vz(format!("VZ BCJ2 压缩失败：{error}")))?;
    let stream_total = streams
        .iter()
        .try_fold(0_usize, |total, stream| total.checked_add(stream.len()))
        .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 流长度溢出".into()))?;
    let mut output = Vec::with_capacity(32 + stream_total);
    for stream in &streams {
        output.extend_from_slice(&(stream.len() as u64).to_le_bytes());
    }
    for stream in streams {
        output.extend_from_slice(&stream);
    }
    Ok(output)
}

pub fn decode_bcj2(data: &[u8], raw_size: u64) -> Result<Vec<u8>> {
    if data.len() < 32 {
        return Err(ArchiveError::Vz("VZ BCJ2 流头不完整".into()));
    }
    let mut lengths = [0_u64; 4];
    for (index, length) in lengths.iter_mut().enumerate() {
        *length = u64::from_le_bytes(data[index * 8..index * 8 + 8].try_into().unwrap());
    }
    let body = &data[32..];
    let total = lengths
        .iter()
        .try_fold(0_u128, |sum, length| sum.checked_add(u128::from(*length)));
    if total != Some(body.len() as u128) {
        return Err(ArchiveError::Vz("VZ BCJ2 四路流长度总和不匹配".into()));
    }
    let mut offset = 0_usize;
    let mut readers = Vec::with_capacity(4);
    for length in lengths {
        let length = usize::try_from(length)
            .map_err(|_| ArchiveError::Vz("VZ BCJ2 分流长度超出平台限制".into()))?;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 分流偏移溢出".into()))?;
        if end > body.len() {
            return Err(ArchiveError::Vz("VZ BCJ2 分流越界".into()));
        }
        readers.push(Cursor::new(&body[offset..end]));
        offset = end;
    }
    let expected_len = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ BCJ2 输出长度超过平台限制".into()))?;
    let mut reader = Bcj2Reader::try_new(readers, raw_size)
        .map_err(|error| ArchiveError::Vz(format!("VZ BCJ2 解压初始化失败：{error}")))?;
    let mut output = Vec::with_capacity(expected_len);
    {
        let mut limited = (&mut reader).take(raw_size.saturating_add(1));
        limited
            .read_to_end(&mut output)
            .map_err(|error| ArchiveError::Vz(format!("VZ BCJ2 解压失败：{error}")))?;
    }
    if output.len() != expected_len {
        return Err(ArchiveError::Vz("VZ BCJ2 输出长度与块声明不一致".into()));
    }
    reader
        .finish()
        .map_err(|error| ArchiveError::Vz(format!("VZ BCJ2 流校验失败：{error}")))?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcg2_round_trips_branch_heavy_bytes() {
        let mut input = Vec::new();
        for index in 0..4096_u32 {
            input.push(0xE8);
            input.extend_from_slice(&(index.wrapping_mul(17)).to_le_bytes());
            input.push(0x90);
        }
        let encoded = encode_bcj2(&input).unwrap();
        assert_ne!(encoded, input);
        assert_eq!(decode_bcj2(&encoded, input.len() as u64).unwrap(), input);
    }

    #[test]
    fn delta_round_trips_media_like_samples() {
        let input: Vec<_> = (0..4096).map(|value| ((value * 7) % 251) as u8).collect();
        let encoded = delta_encode(&input, 4).unwrap();
        assert_eq!(delta_decode(&encoded, 4).unwrap(), input);
    }

    #[test]
    fn filter_chain_round_trips_in_fixed_order() {
        let input: Vec<_> = (0..8192).map(|value| (value % 97) as u8).collect();
        let flags = FilterFlags {
            bcj2: true,
            delta: true,
        };
        let filtered = apply_filters(&input, flags, 4).unwrap();
        assert_eq!(
            undo_filters(filtered, input.len() as u64, flags, 4).unwrap(),
            input
        );
    }
}
