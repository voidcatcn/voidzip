//! VZ v1 container header, block table, compact 3-bit codec table and index.

use std::collections::HashSet;

use super::options::{ArchiveCodec, VzOptions, VzSearchPreset};

use crate::archive::{ArchiveError, Result};

pub const MAGIC: &[u8; 8] = b"VOIDZIP\0";
pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 64;
pub const INDEX_MAGIC: &[u8; 8] = b"VZINDEX\0";
pub const INDEX_HEADER_LEN: usize = 20;
pub const CODEC_BITS: usize = 3;
pub const MAX_ENTRY_COUNT: usize = 1_000_000;
pub const MAX_BLOCK_COUNT: usize = 1_000_000;
pub const MAX_BLOCK_RAW_SIZE: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_INDEX_SIZE: u64 = 512 * 1024 * 1024;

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
const BLOCK_FLAGS_MASK: u8 = BLOCK_FLAG_STORED | BLOCK_FLAG_BCJ2 | BLOCK_FLAG_DELTA;

fn invalid(message: impl Into<String>) -> ArchiveError {
    ArchiveError::Vz(message.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VzArchiveHeader {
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
    pub stored_offset: u64,
    pub stored_size: u64,
    pub raw_crc32: u32,
    pub stored_crc32: u32,
    pub codec: ArchiveCodec,
    pub stored: bool,
    pub filter_bcj2: bool,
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

pub fn build_archive_header(
    options: &VzOptions,
    data_length: u64,
    index_offset: u64,
    index_bytes: &[u8],
) -> Result<[u8; HEADER_LEN]> {
    let index_length =
        u64::try_from(index_bytes.len()).map_err(|_| invalid("VZ 索引大小超出平台限制"))?;
    let mut bytes = [0_u8; HEADER_LEN];
    bytes[0..8].copy_from_slice(MAGIC);
    bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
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
    if version != VERSION {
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
    if index_length < INDEX_HEADER_LEN as u64 || index_length > MAX_INDEX_SIZE {
        return Err(invalid("VZ 索引长度超出允许范围"));
    }
    let file_end = index_offset
        .checked_add(index_length)
        .ok_or_else(|| invalid("VZ 归档长度溢出"))?;
    if file_end != file_len {
        return Err(invalid("VZ 归档长度与文件头不一致"));
    }
    Ok(VzArchiveHeader {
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
    options.validate().map_err(invalid)?;
    if blocks.len() > MAX_BLOCK_COUNT {
        return Err(invalid("VZ 块数量超出限制"));
    }
    if entries.len() > MAX_ENTRY_COUNT {
        return Err(invalid("VZ 条目数量超出限制"));
    }

    let codec_table = pack_codecs(&blocks.iter().map(|block| block.codec).collect::<Vec<_>>());
    let mut payload = Vec::new();
    write_options(&mut payload, options);
    payload.extend_from_slice(
        &u32::try_from(entries.len())
            .map_err(|_| invalid("VZ 条目数量超出限制"))?
            .to_le_bytes(),
    );
    payload.extend_from_slice(
        &u32::try_from(blocks.len())
            .map_err(|_| invalid("VZ 块数量超出限制"))?
            .to_le_bytes(),
    );
    payload.extend_from_slice(
        &u32::try_from(codec_table.len())
            .map_err(|_| invalid("VZ 算法表过大"))?
            .to_le_bytes(),
    );
    payload.extend_from_slice(&codec_table);

    for block in blocks {
        encode_block_record(&mut payload, block);
    }
    for entry in entries {
        encode_entry_record(&mut payload, entry)?;
    }

    let payload_len =
        u32::try_from(payload.len()).map_err(|_| invalid("VZ 索引超过 4 GiB 限制"))?;
    let mut index = Vec::with_capacity(INDEX_HEADER_LEN + payload.len());
    index.extend_from_slice(INDEX_MAGIC);
    index.extend_from_slice(&VERSION.to_le_bytes());
    index.extend_from_slice(&(INDEX_HEADER_LEN as u16).to_le_bytes());
    index.extend_from_slice(&payload_len.to_le_bytes());
    index.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    index.extend_from_slice(&payload);
    Ok(index)
}

pub fn decode_index(bytes: &[u8], header: &VzArchiveHeader, file_len: u64) -> Result<VzIndex> {
    if bytes.len() as u64 != header.index_length {
        return Err(invalid("VZ 索引长度与文件头不一致"));
    }
    if bytes.len() < INDEX_HEADER_LEN {
        return Err(invalid("VZ 索引头不完整"));
    }
    if crc32fast::hash(bytes) != header.index_crc32 {
        return Err(invalid("VZ 索引整体校验失败"));
    }
    if &bytes[0..8] != INDEX_MAGIC {
        return Err(invalid("VZ 索引魔数不匹配"));
    }
    let version = read_array_u16(&bytes[8..10]);
    if version != VERSION {
        return Err(invalid(format!("不支持的 VZ 索引版本：{version}")));
    }
    let header_len = usize::from(read_array_u16(&bytes[10..12]));
    if header_len != INDEX_HEADER_LEN {
        return Err(invalid("VZ 索引头长度无效"));
    }
    let payload_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let payload_crc = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let payload = &bytes[INDEX_HEADER_LEN..];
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
    let options = read_options(&mut reader, search_preset)?;
    let entry_count = reader.u32()? as usize;
    let block_count = reader.u32()? as usize;
    let codec_table_len = reader.u32()? as usize;
    if entry_count > MAX_ENTRY_COUNT {
        return Err(invalid("VZ 条目数量超出限制"));
    }
    if block_count > MAX_BLOCK_COUNT {
        return Err(invalid("VZ 块数量超出限制"));
    }
    if codec_table_len != codec_table_len_for(block_count)? {
        return Err(invalid("VZ 3-bit 算法表长度无效"));
    }
    if VzArchiveHeader::flags_for(&options) != header.flags {
        return Err(invalid("VZ 文件头标志与索引设置不一致"));
    }

    let codec_bytes = reader.take(codec_table_len)?;
    let codecs = unpack_codecs(codec_bytes, block_count)?;
    let mut blocks = Vec::with_capacity(block_count);
    let mut logical_offset = 0_u64;
    let mut stored_offset = header.data_offset;
    for codec in codecs {
        let mut block = decode_block_record(&mut reader, codec)?;
        if block.logical_offset != logical_offset {
            return Err(invalid("VZ 块逻辑偏移不连续"));
        }
        block.stored_offset = stored_offset;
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
        if block.stored && (block.filter_bcj2 || block.filter_delta) {
            return Err(invalid("VZ Stored 块不能同时启用过滤器"));
        }
        if block.filter_delta && !(1..=256).contains(&block.delta_distance) {
            return Err(invalid("VZ Delta 距离无效"));
        }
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

    let mut entries = Vec::with_capacity(entry_count);
    let mut paths = HashSet::with_capacity(entry_count);
    let mut file_total = 0_u64;
    for _ in 0..entry_count {
        let entry = decode_entry_record(&mut reader)?;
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
            if end > logical_offset {
                return Err(invalid("VZ 条目数据范围超出块数据区"));
            }
        }
        entries.push(entry);
    }
    reader.finish()?;
    if file_total != logical_offset {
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

    let expected_file_len = archive_size_from_parts(header.index_offset, header.index_length)?;
    if file_len < expected_file_len {
        return Err(invalid("VZ 归档文件被截断"));
    }
    Ok(VzIndex {
        options,
        blocks,
        entries,
    })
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

fn write_options(out: &mut Vec<u8>, options: &VzOptions) {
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

fn read_options(reader: &mut SliceReader<'_>, search_preset: VzSearchPreset) -> Result<VzOptions> {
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

fn encode_block_record(out: &mut Vec<u8>, block: &BlockRecord) {
    out.extend_from_slice(&block.logical_offset.to_le_bytes());
    out.extend_from_slice(&block.raw_size.to_le_bytes());
    out.extend_from_slice(&block.stored_size.to_le_bytes());
    out.extend_from_slice(&block.raw_crc32.to_le_bytes());
    out.extend_from_slice(&block.stored_crc32.to_le_bytes());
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
    out.push(flags);
    out.push(block.codec_prop);
    out.extend_from_slice(&block.delta_distance.to_le_bytes());
    out.extend_from_slice(&[0_u8; 4]);
}

fn decode_block_record(reader: &mut SliceReader<'_>, codec: ArchiveCodec) -> Result<BlockRecord> {
    let logical_offset = reader.u64()?;
    let raw_size = reader.u64()?;
    let stored_size = reader.u64()?;
    let raw_crc32 = reader.u32()?;
    let stored_crc32 = reader.u32()?;
    let flags = reader.u8()?;
    if flags & !BLOCK_FLAGS_MASK != 0 {
        return Err(invalid("VZ 块记录包含未知标志位"));
    }
    let codec_prop = reader.u8()?;
    let delta_distance = reader.u16()?;
    let reserved = reader.take(4)?;
    if reserved.iter().any(|byte| *byte != 0) {
        return Err(invalid("VZ 块记录保留字段不是零"));
    }
    Ok(BlockRecord {
        logical_offset,
        raw_size,
        stored_offset: 0,
        stored_size,
        raw_crc32,
        stored_crc32,
        codec,
        stored: flags & BLOCK_FLAG_STORED != 0,
        filter_bcj2: flags & BLOCK_FLAG_BCJ2 != 0,
        filter_delta: flags & BLOCK_FLAG_DELTA != 0,
        delta_distance,
        codec_prop,
    })
}

fn encode_entry_record(out: &mut Vec<u8>, entry: &EntryRecord) -> Result<()> {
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

fn decode_entry_record(reader: &mut SliceReader<'_>) -> Result<EntryRecord> {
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
