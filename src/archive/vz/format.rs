//! VZ v1/v2 container header, compact block/entry tables, 3-bit codec table and index.

use std::collections::HashSet;

use super::options::{ArchiveCodec, VzOptions, VzSearchPreset};

use crate::archive::{ArchiveError, Result};

pub const MAGIC: &[u8; 8] = b"VOIDZIP\0";
/// Legacy archives written by VoidZip <= 0.2 remain readable.
pub const VERSION_V1: u16 = 1;
/// Current writer version.
pub const VERSION: u16 = 2;
pub const HEADER_LEN: usize = 64;
pub const INDEX_MAGIC: &[u8; 8] = b"VZINDEX\0";
pub const INDEX_HEADER_LEN_V1: usize = 20;
pub const INDEX_HEADER_LEN: usize = 28;
pub const INDEX_ENCODING_RAW: u8 = 0;
pub const INDEX_ENCODING_ZSTD: u8 = 1;
pub const CODEC_BITS: usize = 3;
pub const MAX_ENTRY_COUNT: usize = 1_000_000;
pub const MAX_BLOCK_COUNT: usize = 1_000_000;
pub const MAX_BLOCK_RAW_SIZE: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_BLOCK_FILTERED_SIZE: u64 = MAX_BLOCK_RAW_SIZE + MAX_BLOCK_RAW_SIZE / 2 + 4096;
pub const MAX_INDEX_SIZE: u64 = 512 * 1024 * 1024;
pub const BCJ2_HEADER_LEN: u64 = 32;

const HEADER_FLAG_BLOCK_ENABLED: u32 = 1 << 0;
const HEADER_FLAG_AUTO_BLOCK_CODEC: u32 = 1 << 1;
const HEADER_FLAG_EXTENSION_SORT: u32 = 1 << 2;
const HEADER_FLAG_BCJ2_AUTO: u32 = 1 << 3;
const HEADER_FLAG_DELTA_AUTO: u32 = 1 << 4;
const HEADER_FLAG_BT4: u32 = 1 << 5;
const HEADER_FLAG_PRESET_SHIFT: u32 = 6;
const HEADER_FLAG_PRESET_MASK: u32 = 0b11 << HEADER_FLAG_PRESET_SHIFT;
const HEADER_FLAGS_MASK: u32 = HEADER_FLAG_BLOCK_ENABLED
    | HEADER_FLAG_AUTO_BLOCK_CODEC
    | HEADER_FLAG_EXTENSION_SORT
    | HEADER_FLAG_BCJ2_AUTO
    | HEADER_FLAG_DELTA_AUTO
    | HEADER_FLAG_BT4
    | HEADER_FLAG_PRESET_MASK;

const BLOCK_FLAG_STORED: u8 = 1 << 0;
const BLOCK_FLAG_BCJ2: u8 = 1 << 1;
const BLOCK_FLAG_DELTA: u8 = 1 << 2;
const BLOCK_FLAG_BCJ_ARCH_SHIFT: u8 = 3;
const BLOCK_FLAG_BCJ_ARCH_MASK: u8 = 0b111 << BLOCK_FLAG_BCJ_ARCH_SHIFT;
const BLOCK_FLAG_BCJ2_SPLIT: u8 = 1 << 7;
const BLOCK_FLAGS_MASK_V1: u8 = BLOCK_FLAG_STORED | BLOCK_FLAG_BCJ2 | BLOCK_FLAG_DELTA;
const BLOCK_FLAGS_MASK_V2: u8 =
    BLOCK_FLAGS_MASK_V1 | BLOCK_FLAG_BCJ_ARCH_MASK | BLOCK_FLAG_BCJ2_SPLIT;

fn invalid(message: impl Into<String>) -> ArchiveError {
    ArchiveError::Vz(message.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VzArchiveHeader {
    pub version: u16,
    pub flags: u32,
    pub data_offset: u64,
    pub data_length: u64,
    pub index_offset: u64,
    pub index_length: u64,
    pub index_crc32: u32,
}

impl VzArchiveHeader {
    pub fn flags_for(options: &VzOptions) -> u32 {
        let mut flags = 0;
        if options.block_enabled {
            flags |= HEADER_FLAG_BLOCK_ENABLED;
        }
        if options.auto_block_codec {
            flags |= HEADER_FLAG_AUTO_BLOCK_CODEC;
        }
        if options.extension_sort {
            flags |= HEADER_FLAG_EXTENSION_SORT;
        }
        if options.bcj2_auto {
            flags |= HEADER_FLAG_BCJ2_AUTO;
        }
        if options.delta_auto {
            flags |= HEADER_FLAG_DELTA_AUTO;
        }
        if options.bt4 {
            flags |= HEADER_FLAG_BT4;
        }
        flags |= u32::from(options.search_preset.header_code()) << HEADER_FLAG_PRESET_SHIFT;
        flags
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockRecord {
    pub logical_offset: u64,
    pub raw_size: u64,
    /// Explicit decoded filter payload size for v2 merged BCJ2 blocks.
    pub filtered_size: Option<u64>,
    pub stored_offset: u64,
    pub stored_size: u64,
    pub raw_crc32: u32,
    pub stored_crc32: u32,
    pub codec: ArchiveCodec,
    pub stored: bool,
    pub filter_bcj2: bool,
    pub filter_bcj_arch: u8,
    pub bcj2_split: bool,
    pub filter_delta: bool,
    pub delta_distance: u16,
    pub codec_prop: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryRecord {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub data_offset: u64,
    pub modified_unix_secs: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VzIndex {
    pub options: VzOptions,
    pub blocks: Vec<BlockRecord>,
    pub entries: Vec<EntryRecord>,
}

pub fn archive_size_from_parts(index_offset: u64, index_length: u64) -> Result<u64> {
    index_offset
        .checked_add(index_length)
        .ok_or_else(|| invalid("VZ 索引偏移溢出"))
}

pub fn max_bcj2_filtered_size(raw_size: u64) -> Result<u64> {
    raw_size
        .checked_mul(2)
        .and_then(|value| value.checked_add(4096))
        .map(|value| value.min(MAX_BLOCK_FILTERED_SIZE))
        .ok_or_else(|| invalid("VZ BCJ2 过滤后大小上限溢出"))
}

fn v2_entry_sort_key(entry: &EntryRecord) -> (u8, u64, &str) {
    let has_data = !entry.is_dir && entry.size > 0;
    (
        u8::from(has_data),
        if has_data { entry.data_offset } else { 0 },
        entry.path.as_str(),
    )
}

fn ordered_v2_entries<'a>(
    blocks: &[BlockRecord],
    entries: &'a [EntryRecord],
) -> Result<Vec<&'a EntryRecord>> {
    let mut ordered: Vec<&EntryRecord> = entries.iter().collect();
    ordered.sort_by(|left, right| v2_entry_sort_key(left).cmp(&v2_entry_sort_key(right)));

    let mut logical_offset = 0_u64;
    for entry in &ordered {
        if entry.is_dir {
            if entry.size != 0 {
                return Err(invalid("VZ 目录条目大小必须为零"));
            }
            continue;
        }
        if entry.size == 0 {
            continue;
        }
        if entry.data_offset != logical_offset {
            return Err(invalid("VZ v2 条目数据偏移必须连续"));
        }
        logical_offset = logical_offset
            .checked_add(entry.size)
            .ok_or_else(|| invalid("VZ v2 条目总大小溢出"))?;
    }
    let block_total = blocks.iter().try_fold(0_u64, |total, block| {
        total
            .checked_add(block.raw_size)
            .ok_or_else(|| invalid("VZ 块总大小溢出"))
    })?;
    if logical_offset != block_total {
        return Err(invalid("VZ 条目总大小与块表不一致"));
    }
    Ok(ordered)
}

pub fn build_archive_header(
    options: &VzOptions,
    data_length: u64,
    index_offset: u64,
    index_bytes: &[u8],
) -> Result<[u8; HEADER_LEN]> {
    build_archive_header_for(VERSION, options, data_length, index_offset, index_bytes)
}

fn build_archive_header_for(
    version: u16,
    options: &VzOptions,
    data_length: u64,
    index_offset: u64,
    index_bytes: &[u8],
) -> Result<[u8; HEADER_LEN]> {
    let index_length =
        u64::try_from(index_bytes.len()).map_err(|_| invalid("VZ 索引大小超出平台限制"))?;
    let mut bytes = [0_u8; HEADER_LEN];
    bytes[0..8].copy_from_slice(MAGIC);
    bytes[8..10].copy_from_slice(&version.to_le_bytes());
    bytes[10..12].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
    bytes[12..16].copy_from_slice(&VzArchiveHeader::flags_for(options).to_le_bytes());
    bytes[16..24].copy_from_slice(&(HEADER_LEN as u64).to_le_bytes());
    bytes[24..32].copy_from_slice(&data_length.to_le_bytes());
    bytes[32..40].copy_from_slice(&index_offset.to_le_bytes());
    bytes[40..48].copy_from_slice(&index_length.to_le_bytes());
    bytes[48..52].copy_from_slice(&crc32fast::hash(index_bytes).to_le_bytes());
    let header_crc = crc32fast::hash(&bytes[..52]);
    bytes[52..56].copy_from_slice(&header_crc.to_le_bytes());
    Ok(bytes)
}

pub fn parse_archive_header(bytes: &[u8], file_len: u64) -> Result<VzArchiveHeader> {
    if bytes.len() < HEADER_LEN {
        return Err(invalid("VZ 文件头不完整"));
    }
    if &bytes[0..8] != MAGIC {
        return Err(invalid("VZ 魔数不匹配"));
    }
    let version = read_array_u16(&bytes[8..10]);
    if !matches!(version, VERSION_V1 | VERSION) {
        return Err(invalid(format!("不支持的 VZ 版本：{version}")));
    }
    let header_len = usize::from(read_array_u16(&bytes[10..12]));
    if header_len != HEADER_LEN {
        return Err(invalid("VZ 文件头长度无效"));
    }
    let stored_crc = u32::from_le_bytes(bytes[52..56].try_into().unwrap());
    if crc32fast::hash(&bytes[..52]) != stored_crc {
        return Err(invalid("VZ 文件头校验失败"));
    }
    if bytes[56..HEADER_LEN].iter().any(|byte| *byte != 0) {
        return Err(invalid("VZ 文件头保留字段不是零"));
    }

    let flags = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    if flags & !HEADER_FLAGS_MASK != 0 {
        return Err(invalid("VZ 文件头包含未知标志位"));
    }
    let data_offset = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    let data_length = u64::from_le_bytes(bytes[24..32].try_into().unwrap());
    let index_offset = u64::from_le_bytes(bytes[32..40].try_into().unwrap());
    let index_length = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
    let index_crc32 = u32::from_le_bytes(bytes[48..52].try_into().unwrap());
    if data_offset != HEADER_LEN as u64 {
        return Err(invalid("VZ 数据区偏移无效"));
    }
    let expected_index = data_offset
        .checked_add(data_length)
        .ok_or_else(|| invalid("VZ 数据长度溢出"))?;
    if index_offset != expected_index {
        return Err(invalid("VZ 索引偏移与数据区不连续"));
    }
    if index_length < INDEX_HEADER_LEN_V1 as u64 || index_length > MAX_INDEX_SIZE {
        return Err(invalid("VZ 索引长度超出允许范围"));
    }
    let file_end = index_offset
        .checked_add(index_length)
        .ok_or_else(|| invalid("VZ 归档长度溢出"))?;
    if file_end != file_len {
        return Err(invalid("VZ 归档长度与文件头不一致"));
    }
    Ok(VzArchiveHeader {
        version,
        flags,
        data_offset,
        data_length,
        index_offset,
        index_length,
        index_crc32,
    })
}

pub fn encode_index(
    options: &VzOptions,
    blocks: &[BlockRecord],
    entries: &[EntryRecord],
) -> Result<Vec<u8>> {
    encode_index_with_validation(options, blocks, entries, true)
}

#[cfg(test)]
pub(super) fn encode_index_unchecked(
    options: &VzOptions,
    blocks: &[BlockRecord],
    entries: &[EntryRecord],
) -> Result<Vec<u8>> {
    encode_index_with_validation(options, blocks, entries, false)
}

fn encode_index_with_validation(
    options: &VzOptions,
    blocks: &[BlockRecord],
    entries: &[EntryRecord],
    validate_paths: bool,
) -> Result<Vec<u8>> {
    options.validate().map_err(invalid)?;
    if blocks.len() > MAX_BLOCK_COUNT {
        return Err(invalid("VZ 块数量超出限制"));
    }
    if entries.len() > MAX_ENTRY_COUNT {
        return Err(invalid("VZ 条目数量超出限制"));
    }
    if validate_paths {
        for entry in entries {
            validate_archive_path(&entry.path)?;
        }
    }
    let ordered_entries = ordered_v2_entries(blocks, entries)?;

    let codec_table = pack_codecs(&blocks.iter().map(|block| block.codec).collect::<Vec<_>>());
    let mut payload = Vec::new();
    write_options_v2(&mut payload, options);
    write_uvarint(&mut payload, entries.len() as u64);
    write_uvarint(&mut payload, blocks.len() as u64);
    payload.extend_from_slice(&codec_table);
    for block in blocks {
        validate_block_record(block, VERSION)?;
        encode_block_record_v2(&mut payload, block)?;
    }
    let mut previous_path = Vec::new();
    for entry in ordered_entries {
        encode_entry_record_v2(&mut payload, entry, &mut previous_path)?;
    }

    let raw_len = u32::try_from(payload.len()).map_err(|_| invalid("VZ 索引超过 4 GiB 限制"))?;
    if u64::from(raw_len) > MAX_INDEX_SIZE {
        return Err(invalid("VZ 索引原始载荷超过大小上限"));
    }
    let index_level = if payload.len() <= 1024 * 1024 && options.memory_mib >= 256 {
        19
    } else if payload.len() <= 64 * 1024 * 1024 {
        9
    } else {
        3
    };
    let compressed = zstd::bulk::compress(&payload, index_level)
        .map_err(|error| invalid(format!("VZ 索引压缩失败：{error}")))?;
    let (encoding, body) = if compressed.len() < payload.len() {
        (INDEX_ENCODING_ZSTD, compressed)
    } else {
        (INDEX_ENCODING_RAW, payload)
    };
    let payload_len = u32::try_from(body.len()).map_err(|_| invalid("VZ 索引超过 4 GiB 限制"))?;
    let total_len = (INDEX_HEADER_LEN as u64)
        .checked_add(u64::from(payload_len))
        .ok_or_else(|| invalid("VZ 索引长度溢出"))?;
    if total_len > MAX_INDEX_SIZE {
        return Err(invalid("VZ 索引超过大小上限"));
    }

    let mut index = Vec::with_capacity(INDEX_HEADER_LEN + body.len());
    index.extend_from_slice(INDEX_MAGIC);
    index.extend_from_slice(&VERSION.to_le_bytes());
    index.extend_from_slice(&(INDEX_HEADER_LEN as u16).to_le_bytes());
    index.extend_from_slice(&payload_len.to_le_bytes());
    index.extend_from_slice(&crc32fast::hash(&body).to_le_bytes());
    index.extend_from_slice(&raw_len.to_le_bytes());
    index.push(encoding);
    index.extend_from_slice(&[0_u8; 3]);
    index.extend_from_slice(&body);
    Ok(index)
}

pub fn decode_index(bytes: &[u8], header: &VzArchiveHeader, file_len: u64) -> Result<VzIndex> {
    if bytes.len() as u64 != header.index_length {
        return Err(invalid("VZ 索引长度与文件头不一致"));
    }
    if bytes.len() < INDEX_HEADER_LEN_V1 {
        return Err(invalid("VZ 索引头不完整"));
    }
    if crc32fast::hash(bytes) != header.index_crc32 {
        return Err(invalid("VZ 索引整体校验失败"));
    }
    if &bytes[0..8] != INDEX_MAGIC {
        return Err(invalid("VZ 索引魔数不匹配"));
    }
    let index_version = read_array_u16(&bytes[8..10]);
    if index_version != header.version {
        return Err(invalid("VZ 索引版本与文件头不一致"));
    }

    let (options, blocks, entries) = match index_version {
        VERSION_V1 => decode_index_v1(bytes, header)?,
        VERSION => decode_index_v2(bytes, header)?,
        _ => return Err(invalid(format!("不支持的 VZ 索引版本：{index_version}"))),
    };
    if VzArchiveHeader::flags_for(&options) != header.flags {
        return Err(invalid("VZ 文件头标志与索引设置不一致"));
    }
    let expected_file_len = archive_size_from_parts(header.index_offset, header.index_length)?;
    if file_len != expected_file_len {
        return Err(invalid("VZ 归档文件长度与文件头不一致"));
    }
    Ok(VzIndex {
        options,
        blocks,
        entries,
    })
}

fn decode_index_v1(
    bytes: &[u8],
    header: &VzArchiveHeader,
) -> Result<(VzOptions, Vec<BlockRecord>, Vec<EntryRecord>)> {
    if bytes.len() < INDEX_HEADER_LEN_V1 {
        return Err(invalid("VZ 索引头不完整"));
    }
    let header_len = usize::from(read_array_u16(&bytes[10..12]));
    if header_len != INDEX_HEADER_LEN_V1 {
        return Err(invalid("VZ 索引头长度无效"));
    }
    let payload_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let payload_crc = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let payload = &bytes[INDEX_HEADER_LEN_V1..];
    if payload.len() != payload_len {
        return Err(invalid("VZ 索引载荷长度不一致"));
    }
    if crc32fast::hash(payload) != payload_crc {
        return Err(invalid("VZ 索引载荷校验失败"));
    }

    let mut reader = SliceReader::new(payload);
    let preset_code = ((header.flags & HEADER_FLAG_PRESET_MASK) >> HEADER_FLAG_PRESET_SHIFT) as u8;
    let search_preset = VzSearchPreset::from_header_code(preset_code)
        .ok_or_else(|| invalid("VZ 文件头包含未知自动选码预设"))?;
    let options = read_options_v1(&mut reader, search_preset)?;
    let entry_count = reader.u32()? as usize;
    let block_count = reader.u32()? as usize;
    let codec_table_len = reader.u32()? as usize;
    if entry_count > MAX_ENTRY_COUNT || block_count > MAX_BLOCK_COUNT {
        return Err(invalid("VZ 条目或块数量超出限制"));
    }
    if codec_table_len != codec_table_len_for(block_count)? {
        return Err(invalid("VZ 3-bit 算法表长度无效"));
    }
    let codecs = unpack_codecs(reader.take(codec_table_len)?, block_count)?;
    let (blocks, logical_total) = decode_block_records(&mut reader, codecs, VERSION_V1, header)?;
    let entries = decode_entry_records_v1(&mut reader, entry_count, logical_total)?;
    reader.finish()?;
    Ok((options, blocks, entries))
}

fn decode_index_v2(
    bytes: &[u8],
    header: &VzArchiveHeader,
) -> Result<(VzOptions, Vec<BlockRecord>, Vec<EntryRecord>)> {
    if bytes.len() < INDEX_HEADER_LEN {
        return Err(invalid("VZ v2 索引头不完整"));
    }
    let header_len = usize::from(read_array_u16(&bytes[10..12]));
    if header_len != INDEX_HEADER_LEN {
        return Err(invalid("VZ v2 索引头长度无效"));
    }
    let payload_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let payload_crc = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let raw_len = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize;
    let encoding = bytes[24];
    if bytes[25..INDEX_HEADER_LEN].iter().any(|byte| *byte != 0) {
        return Err(invalid("VZ v2 索引头保留字段不是零"));
    }
    if u64::try_from(raw_len).unwrap_or(u64::MAX) > MAX_INDEX_SIZE {
        return Err(invalid("VZ v2 索引原始载荷超过大小上限"));
    }
    let body = &bytes[INDEX_HEADER_LEN..];
    if body.len() != payload_len {
        return Err(invalid("VZ v2 索引载荷长度不一致"));
    }
    if crc32fast::hash(body) != payload_crc {
        return Err(invalid("VZ v2 索引载荷校验失败"));
    }
    let decoded: std::borrow::Cow<'_, [u8]> = match encoding {
        INDEX_ENCODING_RAW => {
            if body.len() != raw_len {
                return Err(invalid("VZ v2 原始索引载荷长度不一致"));
            }
            std::borrow::Cow::Borrowed(body)
        }
        INDEX_ENCODING_ZSTD => {
            let bytes = zstd::bulk::decompress(body, raw_len)
                .map_err(|error| invalid(format!("VZ 索引解压失败：{error}")))?;
            if bytes.len() != raw_len {
                return Err(invalid("VZ v2 索引解压长度不一致"));
            }
            std::borrow::Cow::Owned(bytes)
        }
        _ => return Err(invalid("VZ v2 索引编码类型无效")),
    };

    let mut reader = SliceReader::new(&decoded);
    let preset_code = ((header.flags & HEADER_FLAG_PRESET_MASK) >> HEADER_FLAG_PRESET_SHIFT) as u8;
    let search_preset = VzSearchPreset::from_header_code(preset_code)
        .ok_or_else(|| invalid("VZ 文件头包含未知自动选码预设"))?;
    let options = read_options_v2(&mut reader, search_preset)?;
    let entry_count =
        usize::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 条目数量超出平台限制"))?;
    let block_count =
        usize::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 块数量超出平台限制"))?;
    if entry_count > MAX_ENTRY_COUNT || block_count > MAX_BLOCK_COUNT {
        return Err(invalid("VZ 条目或块数量超出限制"));
    }
    let codec_table_len = codec_table_len_for(block_count)?;
    let codecs = unpack_codecs(reader.take(codec_table_len)?, block_count)?;
    let (blocks, logical_total) = decode_block_records(&mut reader, codecs, VERSION, header)?;
    let entries = decode_entry_records_v2(&mut reader, entry_count, logical_total)?;
    reader.finish()?;
    Ok((options, blocks, entries))
}

fn decode_block_records(
    reader: &mut SliceReader<'_>,
    codecs: Vec<ArchiveCodec>,
    version: u16,
    header: &VzArchiveHeader,
) -> Result<(Vec<BlockRecord>, u64)> {
    let mut blocks = Vec::with_capacity(codecs.len());
    let mut logical_offset = 0_u64;
    let mut stored_offset = header.data_offset;
    for codec in codecs {
        let mut block = if version == VERSION_V1 {
            decode_block_record_v1(reader, codec)?
        } else {
            decode_block_record_v2(reader, codec)?
        };
        if version == VERSION_V1 && block.logical_offset != logical_offset {
            return Err(invalid("VZ 块逻辑偏移不连续"));
        }
        block.logical_offset = logical_offset;
        block.stored_offset = stored_offset;
        validate_block_record(&block, version)?;
        logical_offset = logical_offset
            .checked_add(block.raw_size)
            .ok_or_else(|| invalid("VZ 原始数据总量溢出"))?;
        stored_offset = stored_offset
            .checked_add(block.stored_size)
            .ok_or_else(|| invalid("VZ 压缩数据总量溢出"))?;
        blocks.push(block);
    }
    let data_end = header
        .data_offset
        .checked_add(header.data_length)
        .ok_or_else(|| invalid("VZ 数据区长度溢出"))?;
    if stored_offset != data_end {
        return Err(invalid("VZ 块表总大小与数据区不一致"));
    }
    Ok((blocks, logical_offset))
}

fn validate_block_record(block: &BlockRecord, version: u16) -> Result<()> {
    if block.raw_size == 0 || block.raw_size > MAX_BLOCK_RAW_SIZE {
        return Err(invalid("VZ 块原始大小超出允许范围"));
    }
    if block.stored_size == 0 {
        return Err(invalid("VZ 块存储大小不能为零"));
    }
    if block.stored_size > block.raw_size {
        return Err(invalid("VZ 块压缩后大小不能超过原始大小"));
    }
    if block.stored && block.stored_size != block.raw_size {
        return Err(invalid("VZ Stored 块大小与原始大小不一致"));
    }
    if block.filter_bcj2 && block.filter_bcj_arch != 0 {
        return Err(invalid("VZ 块不能同时启用 BCJ2 与架构 BCJ"));
    }
    if block.bcj2_split && !block.filter_bcj2 {
        return Err(invalid("VZ 块 BCJ2 分流标志缺少 BCJ2"));
    }
    if block.filter_bcj_arch > 7 {
        return Err(invalid("VZ 块架构 BCJ 类型无效"));
    }
    if version == VERSION_V1 && (block.filter_bcj_arch != 0 || block.bcj2_split) {
        return Err(invalid("VZ v1 块包含未定义过滤器"));
    }
    let merged_bcj2 = block.filter_bcj2 && !block.bcj2_split;
    match version {
        VERSION_V1 => {
            if block.filtered_size.is_some() {
                return Err(invalid("VZ v1 块不能包含过滤后长度字段"));
            }
        }
        VERSION => {
            if merged_bcj2 {
                let filtered_size = block
                    .filtered_size
                    .ok_or_else(|| invalid("VZ v2 合并 BCJ2 缺少过滤后长度"))?;
                let minimum = block
                    .raw_size
                    .checked_add(BCJ2_HEADER_LEN)
                    .ok_or_else(|| invalid("VZ BCJ2 最小过滤后大小溢出"))?;
                let maximum = max_bcj2_filtered_size(block.raw_size)?;
                if filtered_size < minimum || filtered_size > maximum {
                    return Err(invalid("VZ BCJ2 过滤后大小超出允许范围"));
                }
            } else if block.filtered_size.is_some() {
                return Err(invalid("VZ v2 非合并 BCJ2 块不能包含过滤后长度"));
            }
        }
        _ => return Err(invalid("VZ 块版本无效")),
    }
    if block.stored && (block.filter_bcj2 || block.filter_delta || block.filter_bcj_arch != 0) {
        return Err(invalid("VZ Stored 块不能同时启用过滤器"));
    }
    if block.filter_delta {
        if !(1..=256).contains(&block.delta_distance) {
            return Err(invalid("VZ Delta 距离无效"));
        }
    } else if version != VERSION_V1 && block.delta_distance != 0 {
        return Err(invalid("VZ 未启用 Delta 的块距离必须为零"));
    }
    Ok(())
}

fn decode_entry_records_v1(
    reader: &mut SliceReader<'_>,
    entry_count: usize,
    logical_total: u64,
) -> Result<Vec<EntryRecord>> {
    let mut entries = Vec::with_capacity(entry_count);
    let mut paths = HashSet::with_capacity(entry_count);
    let mut file_total = 0_u64;
    for _ in 0..entry_count {
        let entry = decode_entry_record_v1(reader)?;
        if !paths.insert(entry.path.clone()) {
            return Err(invalid(format!("VZ 条目路径重复：{}", entry.path)));
        }
        if entry.is_dir {
            if entry.size != 0 {
                return Err(invalid("VZ 目录条目大小必须为零"));
            }
        } else {
            file_total = file_total
                .checked_add(entry.size)
                .ok_or_else(|| invalid("VZ 条目总大小溢出"))?;
            let end = entry
                .data_offset
                .checked_add(entry.size)
                .ok_or_else(|| invalid("VZ 条目数据范围溢出"))?;
            if end > logical_total {
                return Err(invalid("VZ 条目数据范围超出块数据区"));
            }
        }
        entries.push(entry);
    }
    validate_entry_file_total(&entries, file_total, logical_total)?;
    Ok(entries)
}

fn decode_entry_records_v2(
    reader: &mut SliceReader<'_>,
    entry_count: usize,
    logical_total: u64,
) -> Result<Vec<EntryRecord>> {
    let mut entries = Vec::with_capacity(entry_count);
    let mut paths = HashSet::with_capacity(entry_count);
    let mut previous_path = Vec::new();
    let mut logical_offset = 0_u64;
    for _ in 0..entry_count {
        let entry = decode_entry_record_v2(reader, &previous_path, logical_offset)?;
        if !paths.insert(entry.path.clone()) {
            return Err(invalid(format!("VZ 条目路径重复：{}", entry.path)));
        }
        if entry.is_dir {
            if entry.size != 0 {
                return Err(invalid("VZ 目录条目大小必须为零"));
            }
        } else if entry.size > 0 {
            logical_offset = logical_offset
                .checked_add(entry.size)
                .ok_or_else(|| invalid("VZ 条目总大小溢出"))?;
        }
        previous_path.clear();
        previous_path.extend_from_slice(entry.path.as_bytes());
        entries.push(entry);
    }
    if logical_offset != logical_total {
        return Err(invalid("VZ 文件总大小与块表不一致"));
    }
    Ok(entries)
}

fn validate_entry_file_total(
    entries: &[EntryRecord],
    file_total: u64,
    logical_total: u64,
) -> Result<()> {
    if file_total != logical_total {
        return Err(invalid("VZ 文件总大小与块表不一致"));
    }
    let mut ranges: Vec<(u64, u64)> = entries
        .iter()
        .filter(|entry| !entry.is_dir && entry.size > 0)
        .map(|entry| (entry.data_offset, entry.data_offset + entry.size))
        .collect();
    ranges.sort_unstable();
    let mut previous_end = 0_u64;
    for (start, end) in ranges {
        if start < previous_end {
            return Err(invalid("VZ 条目数据范围重叠"));
        }
        previous_end = end;
    }
    Ok(())
}

pub fn codec_table_len_for(block_count: usize) -> Result<usize> {
    let bits = block_count
        .checked_mul(CODEC_BITS)
        .ok_or_else(|| invalid("VZ 算法表位数溢出"))?;
    Ok(bits.div_ceil(8))
}

/// Pack one 3-bit codec code per block, least-significant bit first.
pub fn pack_codecs(codecs: &[ArchiveCodec]) -> Vec<u8> {
    let mut bytes = vec![0_u8; (codecs.len() * CODEC_BITS).div_ceil(8)];
    for (index, codec) in codecs.iter().enumerate() {
        let bit = index * CODEC_BITS;
        let byte_index = bit / 8;
        let shift = bit % 8;
        let value = u16::from(codec.code());
        bytes[byte_index] |= (value << shift) as u8;
        if shift > 5 {
            bytes[byte_index + 1] |= (value >> (8 - shift)) as u8;
        }
    }
    bytes
}

pub fn unpack_codecs(bytes: &[u8], block_count: usize) -> Result<Vec<ArchiveCodec>> {
    let expected = codec_table_len_for(block_count)?;
    if bytes.len() != expected {
        return Err(invalid("VZ 3-bit 算法表长度无效"));
    }
    let used_bits = block_count
        .checked_mul(CODEC_BITS)
        .ok_or_else(|| invalid("VZ 算法表位数溢出"))?;
    if used_bits % 8 != 0 && !bytes.is_empty() {
        let used_in_last = used_bits % 8;
        let mask = !((1_u8 << used_in_last) - 1);
        if bytes[bytes.len() - 1] & mask != 0 {
            return Err(invalid("VZ 算法表填充位不是零"));
        }
    }
    let mut codecs = Vec::with_capacity(block_count);
    for index in 0..block_count {
        let bit = index * CODEC_BITS;
        let byte_index = bit / 8;
        let shift = bit % 8;
        let low = u16::from(bytes[byte_index]) >> shift;
        let value = if shift > 5 {
            low | (u16::from(bytes[byte_index + 1]) << (8 - shift))
        } else {
            low
        };
        let code = (value & 0b111) as u8;
        codecs.push(
            ArchiveCodec::from_code(code)
                .ok_or_else(|| invalid(format!("VZ 未知算法编码：{code}")))?,
        );
    }
    Ok(codecs)
}

pub(super) fn write_uvarint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn write_svarint(out: &mut Vec<u8>, value: i64) {
    let encoded = ((value as u64) << 1) ^ ((value >> 63) as u64);
    write_uvarint(out, encoded);
}

pub(super) fn read_uvarint_from_slice(data: &[u8], position: &mut usize) -> Result<u64> {
    let mut value = 0_u64;
    let mut shift = 0_u32;
    for index in 0..10 {
        let byte = *data
            .get(*position)
            .ok_or_else(|| invalid("VZ 索引 varint 被截断"))?;
        *position = position
            .checked_add(1)
            .ok_or_else(|| invalid("VZ 索引偏移溢出"))?;
        if index == 9 && byte > 1 {
            return Err(invalid("VZ 索引 varint 溢出"));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
    Err(invalid("VZ 索引 varint 过长"))
}

fn options_flags(options: &VzOptions) -> u8 {
    let mut flags = 0_u8;
    if options.block_enabled {
        flags |= 1 << 0;
    }
    if options.auto_block_codec {
        flags |= 1 << 1;
    }
    if options.extension_sort {
        flags |= 1 << 2;
    }
    if options.bcj2_auto {
        flags |= 1 << 3;
    }
    if options.delta_auto {
        flags |= 1 << 4;
    }
    if options.bt4 {
        flags |= 1 << 5;
    }
    flags
}

#[cfg(test)]
fn write_options_v1(out: &mut Vec<u8>, options: &VzOptions) {
    out.push(options.archive_codec.code());
    out.push(options.compression_level);
    out.push(u8::from(options.block_enabled));
    out.push(u8::from(options.auto_block_codec));
    out.push(u8::from(options.extension_sort));
    out.push(u8::from(options.bcj2_auto));
    out.push(u8::from(options.delta_auto));
    out.push(u8::from(options.bt4));
    out.push(options.lzma_lc);
    out.push(options.lzma_lp);
    out.push(options.lzma_pb);
    out.push(options.zstd_window_log);
    out.push(options.brotli_lgwin);
    out.push(options.ppmd_order);
    out.extend_from_slice(&options.block_size_mib.to_le_bytes());
    out.extend_from_slice(&options.dictionary_size_mib.to_le_bytes());
    out.extend_from_slice(&options.solid_data_size_mib.to_le_bytes());
    out.extend_from_slice(&options.threads.to_le_bytes());
    out.extend_from_slice(&options.memory_mib.to_le_bytes());
    out.extend_from_slice(&options.delta_distance.to_le_bytes());
}

fn read_options_v1(
    reader: &mut SliceReader<'_>,
    search_preset: VzSearchPreset,
) -> Result<VzOptions> {
    let archive_codec =
        ArchiveCodec::from_code(reader.u8()?).ok_or_else(|| invalid("VZ 索引包含未知打包算法"))?;
    let compression_level = reader.u8()?;
    let block_enabled = read_bool(reader, "块启用标志")?;
    let auto_block_codec = read_bool(reader, "块自动算法标志")?;
    let extension_sort = read_bool(reader, "扩展名排序标志")?;
    let bcj2_auto = read_bool(reader, "BCJ2 标志")?;
    let delta_auto = read_bool(reader, "Delta 标志")?;
    let bt4 = read_bool(reader, "BT4 标志")?;
    let options = VzOptions {
        archive_codec,
        compression_level,
        block_enabled,
        auto_block_codec,
        search_preset,
        extension_sort,
        bcj2_auto,
        delta_auto,
        bt4,
        lzma_lc: reader.u8()?,
        lzma_lp: reader.u8()?,
        lzma_pb: reader.u8()?,
        zstd_window_log: reader.u8()?,
        brotli_lgwin: reader.u8()?,
        ppmd_order: reader.u8()?,
        block_size_mib: reader.u64()?,
        dictionary_size_mib: reader.u32()?,
        solid_data_size_mib: reader.u64()?,
        threads: reader.u16()?,
        memory_mib: reader.u32()?,
        delta_distance: reader.u16()?,
    };
    options.validate().map_err(invalid)?;
    Ok(options)
}

fn write_options_v2(out: &mut Vec<u8>, options: &VzOptions) {
    out.push(options_flags(options));
    out.push(options.archive_codec.code());
    out.push(options.compression_level);
    out.push(options.lzma_lc);
    out.push(options.lzma_lp);
    out.push(options.lzma_pb);
    out.push(options.zstd_window_log);
    out.push(options.brotli_lgwin);
    out.push(options.ppmd_order);
    write_uvarint(out, options.block_size_mib);
    write_uvarint(out, u64::from(options.dictionary_size_mib));
    write_uvarint(out, options.solid_data_size_mib);
    write_uvarint(out, u64::from(options.threads));
    write_uvarint(out, u64::from(options.memory_mib));
    write_uvarint(out, u64::from(options.delta_distance));
}

fn read_options_v2(
    reader: &mut SliceReader<'_>,
    search_preset: VzSearchPreset,
) -> Result<VzOptions> {
    let flags = reader.u8()?;
    if flags & 0b1100_0000 != 0 {
        return Err(invalid("VZ v2 索引设置包含未知标志位"));
    }
    let archive_codec =
        ArchiveCodec::from_code(reader.u8()?).ok_or_else(|| invalid("VZ 索引包含未知打包算法"))?;
    let compression_level = reader.u8()?;
    let lzma_lc = reader.u8()?;
    let lzma_lp = reader.u8()?;
    let lzma_pb = reader.u8()?;
    let zstd_window_log = reader.u8()?;
    let brotli_lgwin = reader.u8()?;
    let ppmd_order = reader.u8()?;
    let block_size_mib = reader.uvarint()?;
    let dictionary_size_mib =
        u32::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 字典大小超出允许范围"))?;
    let solid_data_size_mib = reader.uvarint()?;
    let threads = u16::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 线程数超出允许范围"))?;
    let memory_mib =
        u32::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 内存预算超出允许范围"))?;
    let delta_distance =
        u16::try_from(reader.uvarint()?).map_err(|_| invalid("VZ Delta 距离超出允许范围"))?;
    let options = VzOptions {
        archive_codec,
        compression_level,
        block_enabled: flags & (1 << 0) != 0,
        auto_block_codec: flags & (1 << 1) != 0,
        search_preset,
        extension_sort: flags & (1 << 2) != 0,
        bcj2_auto: flags & (1 << 3) != 0,
        delta_auto: flags & (1 << 4) != 0,
        bt4: flags & (1 << 5) != 0,
        lzma_lc,
        lzma_lp,
        lzma_pb,
        zstd_window_log,
        brotli_lgwin,
        ppmd_order,
        block_size_mib,
        dictionary_size_mib,
        solid_data_size_mib,
        threads,
        memory_mib,
        delta_distance,
    };
    options.validate().map_err(invalid)?;
    Ok(options)
}

fn block_flags_for(block: &BlockRecord, version: u16) -> Result<u8> {
    if block.filter_bcj_arch > 7 {
        return Err(invalid("VZ 块架构 BCJ 类型无效"));
    }
    if version == VERSION_V1 && (block.filter_bcj_arch != 0 || block.bcj2_split) {
        return Err(invalid("VZ v1 不能编码架构 BCJ 或 BCJ2 分流"));
    }
    if block.filter_bcj2 && block.filter_bcj_arch != 0 {
        return Err(invalid("VZ 块不能同时启用 BCJ2 与架构 BCJ"));
    }
    if block.bcj2_split && !block.filter_bcj2 {
        return Err(invalid("VZ 块 BCJ2 分流标志缺少 BCJ2"));
    }
    let merged_bcj2 = block.filter_bcj2 && !block.bcj2_split;
    if version == VERSION_V1 && block.filtered_size.is_some() {
        return Err(invalid("VZ v1 不能编码过滤后长度"));
    }
    if version == VERSION && merged_bcj2 != block.filtered_size.is_some() {
        return Err(invalid("VZ v2 合并 BCJ2 过滤后长度字段不匹配"));
    }
    if block.stored && (block.filter_bcj2 || block.filter_delta || block.filter_bcj_arch != 0) {
        return Err(invalid("VZ Stored 块不能同时启用过滤器"));
    }
    if block.filter_delta {
        if !(1..=256).contains(&block.delta_distance) {
            return Err(invalid("VZ Delta 距离无效"));
        }
    } else if version != VERSION_V1 && block.delta_distance != 0 {
        return Err(invalid("VZ 未启用 Delta 的块距离必须为零"));
    }
    let mut flags = 0_u8;
    if block.stored {
        flags |= BLOCK_FLAG_STORED;
    }
    if block.filter_bcj2 {
        flags |= BLOCK_FLAG_BCJ2;
    }
    if block.filter_delta {
        flags |= BLOCK_FLAG_DELTA;
    }
    flags |= block.filter_bcj_arch << BLOCK_FLAG_BCJ_ARCH_SHIFT;
    if block.bcj2_split {
        flags |= BLOCK_FLAG_BCJ2_SPLIT;
    }
    Ok(flags)
}

fn decode_block_flags(flags: u8, version: u16) -> Result<(bool, bool, u8, bool, bool)> {
    let allowed = if version == VERSION_V1 {
        BLOCK_FLAGS_MASK_V1
    } else {
        BLOCK_FLAGS_MASK_V2
    };
    if flags & !allowed != 0 {
        return Err(invalid("VZ 块记录包含未知标志位"));
    }
    let stored = flags & BLOCK_FLAG_STORED != 0;
    let bcj2 = flags & BLOCK_FLAG_BCJ2 != 0;
    let delta = flags & BLOCK_FLAG_DELTA != 0;
    let bcj_arch = (flags & BLOCK_FLAG_BCJ_ARCH_MASK) >> BLOCK_FLAG_BCJ_ARCH_SHIFT;
    let split = flags & BLOCK_FLAG_BCJ2_SPLIT != 0;
    if version == VERSION_V1 && (bcj_arch != 0 || split) {
        return Err(invalid("VZ v1 块包含未定义过滤器"));
    }
    if bcj2 && bcj_arch != 0 {
        return Err(invalid("VZ 块不能同时启用 BCJ2 与架构 BCJ"));
    }
    if split && !bcj2 {
        return Err(invalid("VZ 块 BCJ2 分流标志缺少 BCJ2"));
    }
    if stored && (bcj2 || delta || bcj_arch != 0) {
        return Err(invalid("VZ Stored 块不能同时启用过滤器"));
    }
    Ok((stored, bcj2, bcj_arch, split, delta))
}

#[cfg(test)]
fn encode_block_record_v1(out: &mut Vec<u8>, block: &BlockRecord) -> Result<()> {
    let flags = block_flags_for(block, VERSION_V1)?;
    out.extend_from_slice(&block.logical_offset.to_le_bytes());
    out.extend_from_slice(&block.raw_size.to_le_bytes());
    out.extend_from_slice(&block.stored_size.to_le_bytes());
    out.extend_from_slice(&block.raw_crc32.to_le_bytes());
    out.extend_from_slice(&block.stored_crc32.to_le_bytes());
    out.push(flags);
    out.push(block.codec_prop);
    out.extend_from_slice(&block.delta_distance.to_le_bytes());
    out.extend_from_slice(&[0_u8; 4]);
    Ok(())
}

fn decode_block_record_v1(
    reader: &mut SliceReader<'_>,
    codec: ArchiveCodec,
) -> Result<BlockRecord> {
    let logical_offset = reader.u64()?;
    let raw_size = reader.u64()?;
    let stored_size = reader.u64()?;
    let raw_crc32 = reader.u32()?;
    let stored_crc32 = reader.u32()?;
    let flags = reader.u8()?;
    let codec_prop = reader.u8()?;
    let delta_distance = reader.u16()?;
    let reserved = reader.take(4)?;
    if reserved.iter().any(|byte| *byte != 0) {
        return Err(invalid("VZ 块记录保留字段不是零"));
    }
    let (stored, filter_bcj2, filter_bcj_arch, bcj2_split, filter_delta) =
        decode_block_flags(flags, VERSION_V1)?;
    Ok(BlockRecord {
        logical_offset,
        raw_size,
        filtered_size: None,
        stored_offset: 0,
        stored_size,
        raw_crc32,
        stored_crc32,
        codec,
        stored,
        filter_bcj2,
        filter_bcj_arch,
        bcj2_split,
        filter_delta,
        delta_distance,
        codec_prop,
    })
}

fn encode_block_record_v2(out: &mut Vec<u8>, block: &BlockRecord) -> Result<()> {
    let flags = block_flags_for(block, VERSION)?;
    write_uvarint(out, block.raw_size);
    write_uvarint(out, block.stored_size);
    out.extend_from_slice(&block.raw_crc32.to_le_bytes());
    out.extend_from_slice(&block.stored_crc32.to_le_bytes());
    out.push(flags);
    out.push(block.codec_prop);
    if block.filter_bcj2 && !block.bcj2_split {
        let filtered_size = block
            .filtered_size
            .ok_or_else(|| invalid("VZ v2 合并 BCJ2 缺少过滤后长度"))?;
        write_uvarint(out, filtered_size);
    }
    if block.filter_delta {
        write_uvarint(out, u64::from(block.delta_distance));
    }
    Ok(())
}

fn decode_block_record_v2(
    reader: &mut SliceReader<'_>,
    codec: ArchiveCodec,
) -> Result<BlockRecord> {
    let raw_size = reader.uvarint()?;
    let stored_size = reader.uvarint()?;
    let raw_crc32 = reader.u32()?;
    let stored_crc32 = reader.u32()?;
    let flags = reader.u8()?;
    let codec_prop = reader.u8()?;
    let (stored, filter_bcj2, filter_bcj_arch, bcj2_split, filter_delta) =
        decode_block_flags(flags, VERSION)?;
    let filtered_size = if filter_bcj2 && !bcj2_split {
        Some(reader.uvarint()?)
    } else {
        None
    };
    let delta_distance = if filter_delta {
        u16::try_from(reader.uvarint()?).map_err(|_| invalid("VZ Delta 距离超出允许范围"))?
    } else {
        0
    };
    Ok(BlockRecord {
        logical_offset: 0,
        raw_size,
        filtered_size,
        stored_offset: 0,
        stored_size,
        raw_crc32,
        stored_crc32,
        codec,
        stored,
        filter_bcj2,
        filter_bcj_arch,
        bcj2_split,
        filter_delta,
        delta_distance,
        codec_prop,
    })
}

#[cfg(test)]
fn encode_entry_record_v1(out: &mut Vec<u8>, entry: &EntryRecord) -> Result<()> {
    validate_archive_path(&entry.path)?;
    let path = entry.path.as_bytes();
    let path_len = u32::try_from(path.len()).map_err(|_| invalid("VZ 条目路径过长"))?;
    out.extend_from_slice(&path_len.to_le_bytes());
    out.push(u8::from(entry.is_dir));
    out.extend_from_slice(&[0_u8; 3]);
    out.extend_from_slice(&entry.size.to_le_bytes());
    out.extend_from_slice(&entry.data_offset.to_le_bytes());
    out.extend_from_slice(&entry.modified_unix_secs.to_le_bytes());
    out.extend_from_slice(path);
    Ok(())
}

fn decode_entry_record_v1(reader: &mut SliceReader<'_>) -> Result<EntryRecord> {
    let path_len = reader.u32()? as usize;
    if path_len == 0 {
        return Err(invalid("VZ 条目路径为空"));
    }
    let is_dir = read_bool(reader, "条目录标志")?;
    let reserved = reader.take(3)?;
    if reserved.iter().any(|byte| *byte != 0) {
        return Err(invalid("VZ 条目保留字段不是零"));
    }
    let size = reader.u64()?;
    let data_offset = reader.u64()?;
    let modified_unix_secs = reader.i64()?;
    let path_bytes = reader.take(path_len)?;
    let path = std::str::from_utf8(path_bytes)
        .map_err(|_| invalid("VZ 条目路径不是有效 UTF-8"))?
        .to_owned();
    validate_archive_path(&path)?;
    Ok(EntryRecord {
        path,
        is_dir,
        size,
        data_offset,
        modified_unix_secs,
    })
}

fn encode_entry_record_v2(
    out: &mut Vec<u8>,
    entry: &EntryRecord,
    previous_path: &mut Vec<u8>,
) -> Result<()> {
    let path = entry.path.as_bytes();
    let prefix_len = previous_path
        .iter()
        .zip(path)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = &path[prefix_len..];
    write_uvarint(out, prefix_len as u64);
    write_uvarint(out, suffix.len() as u64);
    out.push(u8::from(entry.is_dir));
    write_uvarint(out, entry.size);
    write_svarint(out, entry.modified_unix_secs);
    out.extend_from_slice(suffix);
    previous_path.clear();
    previous_path.extend_from_slice(path);
    Ok(())
}

fn decode_entry_record_v2(
    reader: &mut SliceReader<'_>,
    previous_path: &[u8],
    data_offset: u64,
) -> Result<EntryRecord> {
    let prefix_len =
        usize::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 条目路径前缀超出平台限制"))?;
    let suffix_len =
        usize::try_from(reader.uvarint()?).map_err(|_| invalid("VZ 条目路径后缀超出平台限制"))?;
    if prefix_len > previous_path.len() {
        return Err(invalid("VZ 条目路径前缀超出上一条目"));
    }
    let path_len = prefix_len
        .checked_add(suffix_len)
        .ok_or_else(|| invalid("VZ 条目路径长度溢出"))?;
    if path_len == 0 || path_len as u64 > MAX_INDEX_SIZE {
        return Err(invalid("VZ 条目路径长度超出允许范围"));
    }
    let flags = reader.u8()?;
    if flags & !1 != 0 {
        return Err(invalid("VZ 条目包含未知标志位"));
    }
    let size = reader.uvarint()?;
    let modified_unix_secs = reader.svarint()?;
    let suffix = reader.take(suffix_len)?;
    let mut path_bytes = Vec::with_capacity(path_len);
    path_bytes.extend_from_slice(&previous_path[..prefix_len]);
    path_bytes.extend_from_slice(suffix);
    let path = std::str::from_utf8(&path_bytes)
        .map_err(|_| invalid("VZ 条目路径不是有效 UTF-8"))?
        .to_owned();
    validate_archive_path(&path)?;
    Ok(EntryRecord {
        path,
        is_dir: flags & 1 != 0,
        size,
        data_offset,
        modified_unix_secs,
    })
}

pub fn validate_archive_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
    {
        return Err(ArchiveError::UnsafePath(path.to_owned()));
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." || component.contains(':')
        {
            return Err(ArchiveError::UnsafePath(path.to_owned()));
        }
    }
    Ok(())
}

fn read_bool(reader: &mut SliceReader<'_>, field: &str) -> Result<bool> {
    match reader.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid(format!("VZ {field} 值无效"))),
    }
}

fn read_array_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().unwrap())
}

struct SliceReader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> SliceReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(len)
            .ok_or_else(|| invalid("VZ 索引偏移溢出"))?;
        if end > self.data.len() {
            return Err(invalid("VZ 索引数据被截断"));
        }
        let slice = &self.data[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes(bytes.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
    }

    fn i64(&mut self) -> Result<i64> {
        let bytes = self.take(8)?;
        Ok(i64::from_le_bytes(bytes.try_into().unwrap()))
    }

    fn uvarint(&mut self) -> Result<u64> {
        read_uvarint_from_slice(self.data, &mut self.position)
    }

    fn svarint(&mut self) -> Result<i64> {
        let encoded = self.uvarint()?;
        Ok(((encoded >> 1) as i64) ^ (-((encoded & 1) as i64)))
    }

    fn finish(&self) -> Result<()> {
        if self.position != self.data.len() {
            return Err(invalid("VZ 索引包含多余数据"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_index_v1(
        options: &VzOptions,
        blocks: &[BlockRecord],
        entries: &[EntryRecord],
    ) -> Result<Vec<u8>> {
        let codec_table = pack_codecs(&blocks.iter().map(|block| block.codec).collect::<Vec<_>>());
        let mut payload = Vec::new();
        write_options_v1(&mut payload, options);
        payload.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_le_bytes());
        payload.extend_from_slice(&u32::try_from(blocks.len()).unwrap().to_le_bytes());
        payload.extend_from_slice(&u32::try_from(codec_table.len()).unwrap().to_le_bytes());
        payload.extend_from_slice(&codec_table);
        for block in blocks {
            encode_block_record_v1(&mut payload, block)?;
        }
        for entry in entries {
            encode_entry_record_v1(&mut payload, entry)?;
        }
        let payload_len = u32::try_from(payload.len()).unwrap();
        let mut index = Vec::new();
        index.extend_from_slice(INDEX_MAGIC);
        index.extend_from_slice(&VERSION_V1.to_le_bytes());
        index.extend_from_slice(&(INDEX_HEADER_LEN_V1 as u16).to_le_bytes());
        index.extend_from_slice(&payload_len.to_le_bytes());
        index.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
        index.extend_from_slice(&payload);
        Ok(index)
    }

    fn sample_options() -> VzOptions {
        VzOptions {
            block_size_mib: 8,
            dictionary_size_mib: 4,
            solid_data_size_mib: 32,
            threads: 4,
            memory_mib: 256,
            delta_distance: 16,
            ..VzOptions::default()
        }
        .normalized()
    }

    #[test]
    fn v1_index_remains_readable_after_v2_upgrade() {
        let options = sample_options();
        let blocks = vec![BlockRecord {
            logical_offset: 0,
            raw_size: 16,
            filtered_size: None,
            stored_offset: 0,
            stored_size: 5,
            raw_crc32: 1,
            stored_crc32: 2,
            codec: ArchiveCodec::Lzma2,
            stored: false,
            filter_bcj2: false,
            filter_bcj_arch: 0,
            bcj2_split: false,
            filter_delta: false,
            delta_distance: 0,
            codec_prop: 0,
        }];
        let entries = vec![EntryRecord {
            path: "legacy/v1.txt".into(),
            is_dir: false,
            size: 16,
            data_offset: 0,
            modified_unix_secs: 1_700_000_000,
        }];
        let index = encode_index_v1(&options, &blocks, &entries).unwrap();
        let index_offset = HEADER_LEN as u64 + 5;
        let file_len = index_offset + index.len() as u64;
        let header_bytes =
            build_archive_header_for(VERSION_V1, &options, 5, index_offset, &index).unwrap();
        let header = parse_archive_header(&header_bytes, file_len).unwrap();
        let decoded = decode_index(&index, &header, file_len).unwrap();
        assert_eq!(decoded.options, options);
        assert_eq!(decoded.entries, entries);
        assert_eq!(decoded.blocks[0].stored_offset, HEADER_LEN as u64);
    }

    #[test]
    fn v2_index_compresses_metadata_and_preserves_extended_filters() {
        let options = sample_options();
        let blocks = vec![
            BlockRecord {
                logical_offset: 0,
                raw_size: 10,
                filtered_size: None,
                stored_offset: HEADER_LEN as u64,
                stored_size: 8,
                raw_crc32: 11,
                stored_crc32: 12,
                codec: ArchiveCodec::Lzma,
                stored: false,
                filter_bcj2: true,
                filter_bcj_arch: 0,
                bcj2_split: true,
                filter_delta: true,
                delta_distance: 16,
                codec_prop: 0,
            },
            BlockRecord {
                logical_offset: 10,
                raw_size: 20,
                filtered_size: None,
                stored_offset: HEADER_LEN as u64 + 8,
                stored_size: 15,
                raw_crc32: 21,
                stored_crc32: 22,
                codec: ArchiveCodec::Brotli,
                stored: false,
                filter_bcj2: false,
                filter_bcj_arch: 7,
                bcj2_split: false,
                filter_delta: false,
                delta_distance: 0,
                codec_prop: 0,
            },
            BlockRecord {
                logical_offset: 30,
                raw_size: 5,
                filtered_size: Some(80),
                stored_offset: HEADER_LEN as u64 + 23,
                stored_size: 4,
                raw_crc32: 31,
                stored_crc32: 32,
                codec: ArchiveCodec::Lzma,
                stored: false,
                filter_bcj2: true,
                filter_bcj_arch: 0,
                bcj2_split: false,
                filter_delta: false,
                delta_distance: 0,
                codec_prop: 0,
            },
        ];
        let entries = (0..200)
            .map(|index| EntryRecord {
                path: format!("folder-{index:03}/nested/repeated-long-file-name-{index:03}.txt"),
                is_dir: false,
                size: if index == 0 {
                    10
                } else if index == 1 {
                    20
                } else if index == 2 {
                    5
                } else {
                    0
                },
                data_offset: if index == 0 {
                    0
                } else if index == 1 {
                    10
                } else if index == 2 {
                    30
                } else {
                    35
                },
                modified_unix_secs: 1_700_000_000 + index as i64,
            })
            .collect::<Vec<_>>();
        let index = encode_index(&options, &blocks, &entries).unwrap();
        assert_eq!(&index[0..8], INDEX_MAGIC);
        assert_eq!(read_array_u16(&index[8..10]), VERSION);
        assert_eq!(index[24], INDEX_ENCODING_ZSTD);
        let index_offset = HEADER_LEN as u64 + 27;
        let file_len = index_offset + index.len() as u64;
        let header_bytes = build_archive_header(&options, 27, index_offset, &index).unwrap();
        let header = parse_archive_header(&header_bytes, file_len).unwrap();
        let decoded = decode_index(&index, &header, file_len).unwrap();
        assert_eq!(decoded.options, options);
        assert_eq!(decoded.blocks.len(), 3);
        assert!(decoded.blocks[0].filter_bcj2);
        assert!(decoded.blocks[0].bcj2_split);
        assert!(decoded.blocks[0].filter_delta);
        assert_eq!(decoded.blocks[0].delta_distance, 16);
        assert_eq!(decoded.blocks[1].filter_bcj_arch, 7);
        assert!(decoded.blocks[2].filter_bcj2);
        assert!(!decoded.blocks[2].bcj2_split);
        assert_eq!(decoded.blocks[2].filtered_size, Some(80));
        assert_eq!(decoded.entries.len(), entries.len());
        let zero_entry = decoded
            .entries
            .iter()
            .find(|entry| entry.path == entries[199].path)
            .unwrap();
        assert_eq!(zero_entry.size, 0);
        let third_file = decoded
            .entries
            .iter()
            .find(|entry| entry.path == entries[2].path)
            .unwrap();
        assert_eq!(third_file.size, 5);
        assert_eq!(third_file.data_offset, 30);
    }

    #[test]
    fn v2_index_rejects_non_contiguous_entry_offsets() {
        let options = sample_options();
        let blocks = vec![BlockRecord {
            logical_offset: 0,
            raw_size: 10,
            filtered_size: None,
            stored_offset: HEADER_LEN as u64,
            stored_size: 8,
            raw_crc32: 1,
            stored_crc32: 2,
            codec: ArchiveCodec::Zstd,
            stored: false,
            filter_bcj2: false,
            filter_bcj_arch: 0,
            bcj2_split: false,
            filter_delta: false,
            delta_distance: 0,
            codec_prop: 0,
        }];
        let entries = vec![EntryRecord {
            path: "gapped.bin".into(),
            is_dir: false,
            size: 10,
            data_offset: 1,
            modified_unix_secs: 0,
        }];
        assert!(encode_index(&options, &blocks, &entries).is_err());
    }

    #[test]
    fn v2_merged_bcj2_requires_filtered_size() {
        let options = sample_options();
        let blocks = vec![BlockRecord {
            logical_offset: 0,
            raw_size: 10,
            filtered_size: None,
            stored_offset: HEADER_LEN as u64,
            stored_size: 8,
            raw_crc32: 1,
            stored_crc32: 2,
            codec: ArchiveCodec::Lzma,
            stored: false,
            filter_bcj2: true,
            filter_bcj_arch: 0,
            bcj2_split: false,
            filter_delta: false,
            delta_distance: 0,
            codec_prop: 0,
        }];
        let entries = vec![EntryRecord {
            path: "payload.bin".into(),
            is_dir: false,
            size: 10,
            data_offset: 0,
            modified_unix_secs: 0,
        }];
        assert!(encode_index(&options, &blocks, &entries).is_err());
    }

    #[test]
    fn varint_round_trips_boundary_values() {
        for value in [
            0_u64,
            1,
            127,
            128,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            let mut bytes = Vec::new();
            write_uvarint(&mut bytes, value);
            let mut position = 0;
            assert_eq!(
                read_uvarint_from_slice(&bytes, &mut position).unwrap(),
                value
            );
            assert_eq!(position, bytes.len());
        }
    }

    #[test]
    fn codec_table_is_exactly_three_bits_per_block() {
        for count in 0..=33 {
            assert_eq!(codec_table_len_for(count).unwrap(), (count * 3).div_ceil(8));
        }
    }

    #[test]
    fn codec_table_round_trips_across_byte_boundaries() {
        let codecs: Vec<_> = (0..37)
            .map(|index| ArchiveCodec::ALL[index % ArchiveCodec::ALL.len()])
            .collect();
        let packed = pack_codecs(&codecs);
        assert_eq!(packed.len(), (codecs.len() * 3).div_ceil(8));
        assert_eq!(unpack_codecs(&packed, codecs.len()).unwrap(), codecs);
    }

    #[test]
    fn non_zero_padding_bits_are_rejected() {
        let packed = pack_codecs(&[ArchiveCodec::Zstd; 3]);
        assert_eq!(packed.len(), 2);
        let mut corrupted = packed;
        corrupted[1] |= 0b1000_0000;
        assert!(unpack_codecs(&corrupted, 3).is_err());
    }

    #[test]
    fn path_validation_rejects_traversal_and_absolute_paths() {
        assert!(validate_archive_path("folder/file.txt").is_ok());
        assert!(validate_archive_path("../escape").is_err());
        assert!(validate_archive_path("folder/../../escape").is_err());
        assert!(validate_archive_path("/absolute").is_err());
        assert!(validate_archive_path("C:/windows").is_err());
        assert!(validate_archive_path("folder\\file").is_err());
    }
}
