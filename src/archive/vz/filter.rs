//! Reversible VZ prefilters and content detection.

use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::Path;

use lzma_rust2::filter::bcj::{BcjReader, BcjWriter};
use lzma_rust2::filter::bcj2::{Bcj2Options, Bcj2Reader, Bcj2Writer};
use lzma_rust2::filter::delta::{DeltaReader, DeltaWriter};

use crate::archive::{ArchiveError, Result};

pub const BCJ_ARCH_ARM: u8 = 1;
pub const BCJ_ARCH_ARM64: u8 = 2;
pub const BCJ_ARCH_ARM_THUMB: u8 = 3;
pub const BCJ_ARCH_POWERPC: u8 = 4;
pub const BCJ_ARCH_SPARC: u8 = 5;
pub const BCJ_ARCH_IA64: u8 = 6;
pub const BCJ_ARCH_RISCV: u8 = 7;

const ARCH_ARM_BIT: u8 = 1 << (BCJ_ARCH_ARM - 1);
const ARCH_ARM64_BIT: u8 = 1 << (BCJ_ARCH_ARM64 - 1);
const ARCH_ARM_THUMB_BIT: u8 = 1 << (BCJ_ARCH_ARM_THUMB - 1);
const ARCH_POWERPC_BIT: u8 = 1 << (BCJ_ARCH_POWERPC - 1);
const ARCH_SPARC_BIT: u8 = 1 << (BCJ_ARCH_SPARC - 1);
const ARCH_IA64_BIT: u8 = 1 << (BCJ_ARCH_IA64 - 1);
const ARCH_RISCV_BIT: u8 = 1 << (BCJ_ARCH_RISCV - 1);
const MAX_HEADER_READ: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockHints {
    pub executable: bool,
    pub media: bool,
    pub x86: bool,
    pub arch_mask: u8,
}

impl BlockHints {
    pub const fn merge(self, other: Self) -> Self {
        Self {
            executable: self.executable || other.executable,
            media: self.media || other.media,
            x86: self.x86 || other.x86,
            arch_mask: self.arch_mask | other.arch_mask,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FilterFlags {
    pub bcj2: bool,
    pub bcj2_split: bool,
    pub bcj_arch: u8,
    pub delta: bool,
}

impl FilterFlags {
    pub const NONE: Self = Self {
        bcj2: false,
        bcj2_split: false,
        bcj_arch: 0,
        delta: false,
    };
    pub const BCJ2: Self = Self {
        bcj2: true,
        bcj2_split: false,
        bcj_arch: 0,
        delta: false,
    };
    pub const BCJ2_SPLIT: Self = Self {
        bcj2: true,
        bcj2_split: true,
        bcj_arch: 0,
        delta: false,
    };
    pub const DELTA: Self = Self {
        bcj2: false,
        bcj2_split: false,
        bcj_arch: 0,
        delta: true,
    };

    pub const fn is_none(self) -> bool {
        !self.bcj2 && self.bcj_arch == 0 && !self.delta
    }
}

pub enum FilteredBlock {
    Whole(Vec<u8>),
    Bcj2([Vec<u8>; 4]),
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

    let mut prefix = [0_u8; MAX_HEADER_READ];
    let read = File::open(path)
        .and_then(|mut file| file.read(&mut prefix))
        .unwrap_or(0);
    let bytes = &prefix[..read];

    let parsed_arch = parse_executable_arch(bytes);
    let executable_magic = parsed_arch.is_some()
        || bytes.starts_with(b"MZ")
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

    let executable = executable_ext || executable_magic;
    let (mut x86, arch_mask) = parsed_arch.unwrap_or((false, 0));
    if executable && !x86 && arch_mask == 0 {
        x86 = true;
    }
    BlockHints {
        executable,
        media: media_ext || media_magic,
        x86,
        arch_mask,
    }
}

fn parse_executable_arch(bytes: &[u8]) -> Option<(bool, u8)> {
    if bytes.starts_with(b"\x7FELF") {
        let machine = bytes
            .get(18..20)
            .map(|raw| u16::from_le_bytes([raw[0], raw[1]]))?;
        let (x86, mask) = match machine {
            3 | 62 => (true, 0),
            40 => (false, ARCH_ARM_BIT),
            183 => (false, ARCH_ARM64_BIT),
            20 | 21 => (false, ARCH_POWERPC_BIT),
            2 | 43 => (false, ARCH_SPARC_BIT),
            50 => (false, ARCH_IA64_BIT),
            243 => (false, ARCH_RISCV_BIT),
            _ => (true, 0),
        };
        return Some((x86, mask));
    }
    if bytes.starts_with(b"MZ") {
        let pe_offset = bytes
            .get(0x3c..0x40)
            .map(|raw| u32::from_le_bytes(raw.try_into().unwrap()) as usize)
            .unwrap_or(usize::MAX);
        if let Some(header) = bytes.get(pe_offset..pe_offset.saturating_add(6))
            && &header[..4] == b"PE\0\0"
        {
            let machine = u16::from_le_bytes([header[4], header[5]]);
            let (x86, mask) = match machine {
                0x014c | 0x8664 => (true, 0),
                0x01c0 | 0x01c4 => (false, ARCH_ARM_BIT),
                0x01c2 => (false, ARCH_ARM_THUMB_BIT),
                0xaa64 => (false, ARCH_ARM64_BIT),
                0x0200 => (false, ARCH_IA64_BIT),
                0x01f0 | 0x01f1 => (false, ARCH_POWERPC_BIT),
                0x5032 | 0x5064 | 0x5128 | 0x6232 | 0x6264 => (false, ARCH_RISCV_BIT),
                _ => (true, 0),
            };
            return Some((x86, mask));
        }
        return Some((true, 0));
    }
    let magic = bytes.get(0..4)?;
    match magic {
        [0xCE, 0xFA, 0xED, 0xFE] | [0xFE, 0xED, 0xFA, 0xCE] => {
            let cpu = read_macho_cpu(bytes, magic[0] == 0xCE)?;
            Some(map_macho_cpu(cpu))
        }
        [0xCF, 0xFA, 0xED, 0xFE] | [0xFE, 0xED, 0xFA, 0xCF] => {
            let cpu = read_macho_cpu(bytes, magic[0] == 0xCF)?;
            Some(map_macho_cpu(cpu))
        }
        [0xCA, 0xFE, 0xBA, 0xBE] => Some(parse_macho_fat(bytes, true)),
        [0xBE, 0xBA, 0xFE, 0xCA] => Some(parse_macho_fat(bytes, false)),
        _ => None,
    }
}

fn read_macho_cpu(bytes: &[u8], little_endian: bool) -> Option<u32> {
    let raw = bytes.get(4..8)?;
    Some(if little_endian {
        u32::from_le_bytes(raw.try_into().unwrap())
    } else {
        u32::from_be_bytes(raw.try_into().unwrap())
    })
}

fn map_macho_cpu(cpu: u32) -> (bool, u8) {
    match cpu {
        7 | 0x0100_0007 => (true, 0),
        12 => (false, ARCH_ARM_BIT),
        0x0100_000c => (false, ARCH_ARM64_BIT),
        18 | 0x0100_0012 => (false, ARCH_POWERPC_BIT),
        _ => (true, 0),
    }
}

fn parse_macho_fat(bytes: &[u8], big_endian: bool) -> (bool, u8) {
    let count = bytes
        .get(4..8)
        .map(|raw| {
            if big_endian {
                u32::from_be_bytes(raw.try_into().unwrap())
            } else {
                u32::from_le_bytes(raw.try_into().unwrap())
            }
        })
        .unwrap_or(0) as usize;
    let mut x86 = false;
    let mut mask = 0_u8;
    for index in 0..count.min(16) {
        let start = 8 + index * 20;
        let Some(raw) = bytes.get(start..start + 4) else {
            break;
        };
        let cpu = if big_endian {
            u32::from_be_bytes(raw.try_into().unwrap())
        } else {
            u32::from_le_bytes(raw.try_into().unwrap())
        };
        let (is_x86, arch) = map_macho_cpu(cpu);
        x86 |= is_x86;
        mask |= arch;
    }
    if !x86 && mask == 0 {
        (true, 0)
    } else {
        (x86, mask)
    }
}
pub fn filter_candidates(
    options: &super::options::VzOptions,
    hints: BlockHints,
) -> Vec<FilterFlags> {
    let mut bcj_filters = Vec::new();
    if options.bcj2_auto {
        if hints.x86 {
            bcj_filters.push(FilterFlags::BCJ2);
            bcj_filters.push(FilterFlags::BCJ2_SPLIT);
        }
        for code in [
            BCJ_ARCH_ARM,
            BCJ_ARCH_ARM64,
            BCJ_ARCH_ARM_THUMB,
            BCJ_ARCH_POWERPC,
            BCJ_ARCH_SPARC,
            BCJ_ARCH_IA64,
            BCJ_ARCH_RISCV,
        ] {
            if hints.arch_mask & arch_bit(code) != 0 {
                bcj_filters.push(FilterFlags {
                    bcj2: false,
                    bcj2_split: false,
                    bcj_arch: code,
                    delta: false,
                });
            }
        }
    }

    let mut candidates = vec![FilterFlags::NONE];
    candidates.extend(bcj_filters.iter().copied());
    if options.delta_auto && hints.media {
        candidates.push(FilterFlags::DELTA);
        for filter in bcj_filters {
            candidates.push(FilterFlags {
                delta: true,
                ..filter
            });
        }
    }
    candidates
}

const fn arch_bit(code: u8) -> u8 {
    1 << (code - 1)
}

/// Apply filters in fixed forward order: Delta, then BCJ/BCJ2.
pub fn apply_filters(
    data: &[u8],
    flags: FilterFlags,
    delta_distance: u16,
) -> Result<FilteredBlock> {
    let mut filtered = if flags.delta {
        delta_encode(data, usize::from(delta_distance))?
    } else {
        data.to_vec()
    };
    if flags.bcj2 {
        return if flags.bcj2_split {
            Ok(FilteredBlock::Bcj2(encode_bcj2_streams(&filtered)?))
        } else {
            Ok(FilteredBlock::Whole(encode_bcj2(&filtered)?))
        };
    }
    if flags.bcj_arch != 0 {
        filtered = encode_bcj_arch(&filtered, flags.bcj_arch)?;
    }
    Ok(FilteredBlock::Whole(filtered))
}

/// Undo whole-buffer filters in reverse order: BCJ/BCJ2 first, then Delta.
pub fn undo_filters(
    mut data: Vec<u8>,
    raw_size: u64,
    flags: FilterFlags,
    delta_distance: u16,
) -> Result<Vec<u8>> {
    if flags.bcj2 && flags.bcj_arch != 0 {
        return Err(ArchiveError::Vz("VZ 块不能同时启用 BCJ2 与架构 BCJ".into()));
    }
    if flags.bcj2_split {
        return Err(ArchiveError::Vz("VZ 分流 BCJ2 必须使用流式逆变换".into()));
    }
    let expected = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ 过滤后数据超过平台大小限制".into()))?;
    if flags.bcj2 {
        data = decode_bcj2(&data, raw_size)?;
    } else if flags.bcj_arch != 0 {
        data = decode_bcj_arch(data, raw_size, flags.bcj_arch)?;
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

pub fn encode_bcj2_streams(data: &[u8]) -> Result<[Vec<u8>; 4]> {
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
    Ok(streams)
}

pub fn encode_bcj2(data: &[u8]) -> Result<Vec<u8>> {
    let streams = encode_bcj2_streams(data)?;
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
    let raw_streams = lengths[..3]
        .iter()
        .try_fold(0_u128, |sum, length| sum.checked_add(u128::from(*length)));
    if raw_streams != Some(u128::from(raw_size)) {
        return Err(ArchiveError::Vz(
            "VZ BCJ2 前三路流长度与块原始大小不匹配".into(),
        ));
    }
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
    read_bcj2(readers, raw_size)
}

pub fn undo_bcj2_streams(streams: &[Vec<u8>; 4], raw_size: u64) -> Result<Vec<u8>> {
    let mut raw_streams = 0_u64;
    for stream in &streams[..3] {
        let length = u64::try_from(stream.len())
            .map_err(|_| ArchiveError::Vz("VZ BCJ2 分流长度超过平台限制".into()))?;
        raw_streams = raw_streams
            .checked_add(length)
            .ok_or_else(|| ArchiveError::Vz("VZ BCJ2 前三路分流长度溢出".into()))?;
    }
    if raw_streams != raw_size {
        return Err(ArchiveError::Vz(
            "VZ BCJ2 前三路分流长度与块原始大小不一致".into(),
        ));
    }
    let readers = streams
        .iter()
        .map(|stream| Cursor::new(stream.as_slice()))
        .collect::<Vec<_>>();
    read_bcj2(readers, raw_size)
}

fn read_bcj2(readers: Vec<Cursor<&[u8]>>, raw_size: u64) -> Result<Vec<u8>> {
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

pub fn encode_bcj_arch(data: &[u8], arch: u8) -> Result<Vec<u8>> {
    let capacity = Vec::with_capacity(data.len());
    let mut writer: BcjWriter<Vec<u8>> = match arch {
        BCJ_ARCH_ARM => BcjWriter::new_arm(capacity, 0),
        BCJ_ARCH_ARM64 => BcjWriter::new_arm64(capacity, 0),
        BCJ_ARCH_ARM_THUMB => BcjWriter::new_arm_thumb(capacity, 0),
        BCJ_ARCH_POWERPC => BcjWriter::new_ppc(capacity, 0),
        BCJ_ARCH_SPARC => BcjWriter::new_sparc(capacity, 0),
        BCJ_ARCH_IA64 => BcjWriter::new_ia64(capacity, 0),
        BCJ_ARCH_RISCV => BcjWriter::new_riscv(capacity, 0),
        _ => return Err(ArchiveError::Vz("VZ 架构 BCJ 类型无效".into())),
    };
    writer
        .write_all(data)
        .map_err(|error| ArchiveError::Vz(format!("VZ 架构 BCJ 编码失败：{error}")))?;
    let output = writer
        .finish()
        .map_err(|error| ArchiveError::Vz(format!("VZ 架构 BCJ 收尾失败：{error}")))?;
    if output.len() != data.len() {
        return Err(ArchiveError::Vz("VZ 架构 BCJ 输出长度异常".into()));
    }
    Ok(output)
}

pub fn decode_bcj_arch(data: Vec<u8>, raw_size: u64, arch: u8) -> Result<Vec<u8>> {
    let cursor = Cursor::new(data);
    let reader: BcjReader<Cursor<Vec<u8>>> = match arch {
        BCJ_ARCH_ARM => BcjReader::new_arm(cursor, 0),
        BCJ_ARCH_ARM64 => BcjReader::new_arm64(cursor, 0),
        BCJ_ARCH_ARM_THUMB => BcjReader::new_arm_thumb(cursor, 0),
        BCJ_ARCH_POWERPC => BcjReader::new_ppc(cursor, 0),
        BCJ_ARCH_SPARC => BcjReader::new_sparc(cursor, 0),
        BCJ_ARCH_IA64 => BcjReader::new_ia64(cursor, 0),
        BCJ_ARCH_RISCV => BcjReader::new_riscv(cursor, 0),
        _ => return Err(ArchiveError::Vz("VZ 架构 BCJ 类型无效".into())),
    };
    let expected = usize::try_from(raw_size)
        .map_err(|_| ArchiveError::Vz("VZ 架构 BCJ 输出长度超过平台限制".into()))?;
    let mut output = Vec::with_capacity(expected);
    let mut limited = reader.take(raw_size.saturating_add(1));
    limited
        .read_to_end(&mut output)
        .map_err(|error| ArchiveError::Vz(format!("VZ 架构 BCJ 解码失败：{error}")))?;
    if output.len() != expected {
        return Err(ArchiveError::Vz(
            "VZ 架构 BCJ 输出长度与块声明不一致".into(),
        ));
    }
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
    fn bcj2_split_streams_round_trip_independently() {
        let mut input = Vec::new();
        for index in 0..8192_u32 {
            input.push(0xE8);
            input.extend_from_slice(&(index.wrapping_mul(29)).to_le_bytes());
            input.push(0x90);
        }
        let streams = encode_bcj2_streams(&input).unwrap();
        assert!(streams.iter().any(|stream| !stream.is_empty()));
        assert_eq!(
            undo_bcj2_streams(&streams, input.len() as u64).unwrap(),
            input
        );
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
            bcj2_split: true,
            bcj_arch: 0,
            delta: true,
        };
        let filtered = apply_filters(&input, flags, 4).unwrap();
        let FilteredBlock::Bcj2(streams) = filtered else {
            panic!("BCJ2 must produce split streams");
        };
        let after_bcj2 = undo_bcj2_streams(&streams, input.len() as u64).unwrap();
        assert_eq!(delta_decode(&after_bcj2, 4).unwrap(), input);
    }

    #[test]
    fn architecture_bcj_filters_round_trip() {
        let input: Vec<_> = (0..16_384)
            .map(|index| ((index * 37 + index / 11) % 251) as u8)
            .collect();
        for arch in [
            BCJ_ARCH_ARM,
            BCJ_ARCH_ARM64,
            BCJ_ARCH_ARM_THUMB,
            BCJ_ARCH_POWERPC,
            BCJ_ARCH_SPARC,
            BCJ_ARCH_IA64,
            BCJ_ARCH_RISCV,
        ] {
            let encoded = encode_bcj_arch(&input, arch).unwrap();
            let decoded = decode_bcj_arch(encoded, input.len() as u64, arch).unwrap();
            assert_eq!(decoded, input, "architecture BCJ {arch} failed");
        }
    }

    #[test]
    fn executable_architecture_hints_parse_elf_pe_and_macho_magic() {
        let mut elf = vec![0_u8; 64];
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[18..20].copy_from_slice(&183_u16.to_le_bytes());
        assert_eq!(parse_executable_arch(&elf), Some((false, ARCH_ARM64_BIT)));

        let mut pe = vec![0_u8; 256];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&128_u32.to_le_bytes());
        pe[128..132].copy_from_slice(b"PE\0\0");
        pe[132..134].copy_from_slice(&0xaa64_u16.to_le_bytes());
        assert_eq!(parse_executable_arch(&pe), Some((false, ARCH_ARM64_BIT)));

        let mut macho = vec![0_u8; 32];
        macho[0..4].copy_from_slice(&[0xCF, 0xFA, 0xED, 0xFE]);
        macho[4..8].copy_from_slice(&0x0100_000c_u32.to_le_bytes());
        assert_eq!(parse_executable_arch(&macho), Some((false, ARCH_ARM64_BIT)));
    }

    #[test]
    fn candidates_cover_x86_arm_and_delta_combinations() {
        let options = super::super::options::VzOptions::default();
        let hints = BlockHints {
            executable: true,
            media: true,
            x86: true,
            arch_mask: ARCH_ARM64_BIT | ARCH_RISCV_BIT,
        };
        let candidates = filter_candidates(&options, hints);
        assert!(candidates.contains(&FilterFlags::BCJ2));
        assert!(candidates.contains(&FilterFlags::BCJ2_SPLIT));
        assert!(candidates.contains(&FilterFlags::DELTA));
        assert!(
            candidates
                .iter()
                .any(|flags| flags.bcj_arch == BCJ_ARCH_ARM64)
        );
        assert!(
            candidates
                .iter()
                .any(|flags| flags.bcj_arch == BCJ_ARCH_RISCV)
        );
        assert!(
            candidates
                .iter()
                .any(|flags| flags.bcj2 && !flags.bcj2_split && flags.delta)
        );
        assert!(
            candidates
                .iter()
                .any(|flags| flags.bcj2 && flags.bcj2_split && flags.delta)
        );
        assert!(
            candidates
                .iter()
                .any(|flags| flags.bcj_arch == BCJ_ARCH_RISCV && flags.delta)
        );
    }
}
