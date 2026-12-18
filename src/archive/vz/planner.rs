//! Deterministic VZ planning: extension sorting, solid grouping and block splitting.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::filter::{BlockHints, detect_file_hints};
use super::format::{EntryRecord, validate_archive_path};
use super::options::{MIB, VzOptions};
use crate::archive::{ArchiveError, InputEntry, Result};

#[derive(Clone, Debug)]
pub struct DataPart {
    pub source: PathBuf,
    pub source_offset: u64,
    pub len: u64,
    pub extension: String,
    pub hints: BlockHints,
}

#[derive(Clone, Debug)]
pub struct BlockSpec {
    pub index: usize,
    pub logical_offset: u64,
    pub raw_size: u64,
    pub parts: Vec<DataPart>,
    pub hints: BlockHints,
}

#[derive(Clone, Debug)]
pub struct VzPlan {
    pub entries: Vec<EntryRecord>,
    pub blocks: Vec<BlockSpec>,
    pub total_raw_size: u64,
}

#[derive(Clone, Debug)]
struct FilePlan {
    entry_index: usize,
    name: String,
    extension: String,
    source: PathBuf,
    size: u64,
    hints: BlockHints,
}

pub fn build_plan(inputs: &[InputEntry], options: &VzOptions) -> Result<VzPlan> {
    let mut entries = Vec::with_capacity(inputs.len());
    let mut files = Vec::new();

    for (entry_index, input) in inputs.iter().enumerate() {
        validate_archive_path(&input.name)?;
        let metadata = std::fs::metadata(&input.source)?;
        let modified_unix_secs = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
            .unwrap_or(-1);
        entries.push(EntryRecord {
            path: input.name.clone(),
            is_dir: input.is_dir,
            size: if input.is_dir { 0 } else { metadata.len() },
            data_offset: 0,
            modified_unix_secs,
        });
        if !input.is_dir {
            let extension = extension_key(&input.name);
            files.push(FilePlan {
                entry_index,
                name: input.name.clone(),
                extension,
                source: input.source.clone(),
                size: metadata.len(),
                hints: detect_file_hints(&input.source),
            });
        }
    }

    let mut order: Vec<usize> = (0..files.len()).collect();
    if options.extension_sort {
        order.sort_by(|left, right| {
            let left_file = &files[*left];
            let right_file = &files[*right];
            left_file
                .extension
                .cmp(&right_file.extension)
                .then_with(|| left_file.name.cmp(&right_file.name))
        });
    }

    let solid_limit = options.solid_size_bytes().max(1);
    let mut groups: Vec<Vec<DataPart>> = Vec::new();
    let mut current_group = Vec::new();
    let mut current_group_size = 0_u64;
    let mut logical_cursor = 0_u64;

    for file_index in order {
        let file = &files[file_index];
        entries[file.entry_index].data_offset = logical_cursor;
        entries[file.entry_index].size = file.size;
        let mut source_offset = 0_u64;
        let mut remaining = file.size;

        while remaining > 0 {
            if current_group_size == solid_limit {
                groups.push(std::mem::take(&mut current_group));
                current_group_size = 0;
            }
            let room = solid_limit.saturating_sub(current_group_size).max(1);
            let take = remaining.min(room);
            current_group.push(DataPart {
                source: file.source.clone(),
                source_offset,
                len: take,
                extension: file.extension.clone(),
                hints: file.hints,
            });
            current_group_size = current_group_size
                .checked_add(take)
                .ok_or_else(|| ArchiveError::Vz("VZ 固实组大小溢出".into()))?;
            logical_cursor = logical_cursor
                .checked_add(take)
                .ok_or_else(|| ArchiveError::Vz("VZ 原始数据总量溢出".into()))?;
            source_offset = source_offset
                .checked_add(take)
                .ok_or_else(|| ArchiveError::Vz("VZ 源文件偏移溢出".into()))?;
            remaining -= take;
        }
    }
    if !current_group.is_empty() {
        groups.push(current_group);
    }

    let block_limit = if options.block_enabled {
        options.block_size_bytes().max(1)
    } else {
        u64::MAX
    };
    let align_extensions =
        options.block_enabled && options.block_size_bytes() < options.solid_size_bytes();
    let mut blocks = Vec::new();
    let mut block_cursor = 0_u64;
    for group in groups {
        append_group_blocks(
            group,
            block_limit,
            align_extensions,
            &mut blocks,
            &mut block_cursor,
        )?;
    }
    if block_cursor != logical_cursor {
        return Err(ArchiveError::Vz("VZ 规划块总大小不一致".into()));
    }

    Ok(VzPlan {
        entries,
        blocks,
        total_raw_size: logical_cursor,
    })
}

fn append_group_blocks(
    group: Vec<DataPart>,
    block_limit: u64,
    align_extensions: bool,
    blocks: &mut Vec<BlockSpec>,
    block_cursor: &mut u64,
) -> Result<()> {
    let mut current_parts = Vec::new();
    let mut current_size = 0_u64;
    let mut current_hints = BlockHints::default();
    let mut current_extension: Option<String> = None;
    let extension_floor = (block_limit / 8).max(1);
    let group_size = group
        .iter()
        .try_fold(0_u64, |total, part| total.checked_add(part.len))
        .ok_or_else(|| ArchiveError::Vz("VZ 固实组大小溢出".into()))?;
    let align_extensions = align_extensions && group_size > block_limit;

    for part in group {
        if align_extensions
            && current_size >= extension_floor
            && current_extension.as_deref() != Some(part.extension.as_str())
        {
            finish_block(
                &mut current_parts,
                &mut current_size,
                &mut current_hints,
                blocks,
                block_cursor,
            )?;
        }
        current_extension = Some(part.extension.clone());
        let mut source_offset = part.source_offset;
        let mut remaining = part.len;
        while remaining > 0 {
            if current_size == block_limit {
                finish_block(
                    &mut current_parts,
                    &mut current_size,
                    &mut current_hints,
                    blocks,
                    block_cursor,
                )?;
                current_extension = Some(part.extension.clone());
            }
            let room = block_limit.saturating_sub(current_size).max(1);
            let take = remaining.min(room);
            current_parts.push(DataPart {
                source: part.source.clone(),
                source_offset,
                len: take,
                extension: part.extension.clone(),
                hints: part.hints,
            });
            current_hints = current_hints.merge(part.hints);
            current_size = current_size
                .checked_add(take)
                .ok_or_else(|| ArchiveError::Vz("VZ 块大小溢出".into()))?;
            source_offset = source_offset
                .checked_add(take)
                .ok_or_else(|| ArchiveError::Vz("VZ 块源偏移溢出".into()))?;
            remaining -= take;
            if current_size == block_limit {
                finish_block(
                    &mut current_parts,
                    &mut current_size,
                    &mut current_hints,
                    blocks,
                    block_cursor,
                )?;
                current_extension = Some(part.extension.clone());
            }
        }
    }
    finish_block(
        &mut current_parts,
        &mut current_size,
        &mut current_hints,
        blocks,
        block_cursor,
    )
}

fn finish_block(
    parts: &mut Vec<DataPart>,
    size: &mut u64,
    hints: &mut BlockHints,
    blocks: &mut Vec<BlockSpec>,
    block_cursor: &mut u64,
) -> Result<()> {
    if *size == 0 {
        return Ok(());
    }
    let index = blocks.len();
    let size_value = *size;
    blocks.push(BlockSpec {
        index,
        logical_offset: *block_cursor,
        raw_size: size_value,
        parts: std::mem::take(parts),
        hints: std::mem::take(hints),
    });
    *block_cursor = block_cursor
        .checked_add(size_value)
        .ok_or_else(|| ArchiveError::Vz("VZ 块逻辑偏移溢出".into()))?;
    *size = 0;
    Ok(())
}

pub fn read_block(spec: &BlockSpec) -> Result<Vec<u8>> {
    let size = usize::try_from(spec.raw_size)
        .map_err(|_| ArchiveError::Vz("VZ 块超过平台可寻址大小".into()))?;
    let mut raw = vec![0_u8; size];
    let mut position = 0_usize;
    for part in &spec.parts {
        let part_len = usize::try_from(part.len)
            .map_err(|_| ArchiveError::Vz("VZ 数据片段超过平台大小".into()))?;
        let end = position
            .checked_add(part_len)
            .ok_or_else(|| ArchiveError::Vz("VZ 块偏移溢出".into()))?;
        if end > raw.len() {
            return Err(ArchiveError::Vz("VZ 块数据片段越界".into()));
        }
        let mut file = File::open(&part.source)?;
        if part.source_offset != 0 {
            file.seek(SeekFrom::Start(part.source_offset))?;
        }
        file.read_exact(&mut raw[position..end])?;
        position = end;
    }
    if position != raw.len() {
        return Err(ArchiveError::Vz("VZ 块数据不足".into()));
    }
    Ok(raw)
}

fn extension_key(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub fn candidate_block_sizes(options: &VzOptions, total_raw_size: u64) -> Vec<u64> {
    let total_mib = total_raw_size.div_ceil(MIB).max(1);
    let total_ceiling = total_mib
        .min(super::options::MAX_BLOCK_SIZE_MIB)
        .next_power_of_two();
    let solid_cap = options
        .solid_data_size_mib
        .clamp(1, super::options::MAX_SOLID_SIZE_MIB);
    let mut candidates: Vec<u64> = super::options::BLOCK_SIZE_PRESETS
        .iter()
        .copied()
        .take_while(|size| *size <= total_ceiling)
        .map(|size| size.min(solid_cap))
        .collect();
    if candidates.is_empty() {
        candidates.push(solid_cap.max(1));
    }
    if options.block_size_mib <= total_ceiling {
        let effective = options.block_size_mib.min(solid_cap);
        if !candidates.contains(&effective) {
            candidates.push(effective);
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}

pub fn total_raw_size_from_inputs(inputs: &[InputEntry]) -> Result<u64> {
    inputs
        .iter()
        .filter(|entry| !entry.is_dir)
        .try_fold(0_u64, |total, entry| {
            let size = std::fs::metadata(&entry.source)?.len();
            total
                .checked_add(size)
                .ok_or_else(|| ArchiveError::Vz("VZ 输入文件总大小溢出".into()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, source: PathBuf, is_dir: bool) -> InputEntry {
        InputEntry {
            source,
            name: name.to_owned(),
            is_dir,
        }
    }

    #[test]
    fn extension_boundaries_seal_major_blocks_before_mixing() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("payload.bin");
        let txt = temp.path().join("notes.txt");
        std::fs::write(&bin, vec![3_u8; 700 * 1024]).unwrap();
        std::fs::write(&txt, vec![4_u8; 500 * 1024]).unwrap();
        let inputs = vec![
            entry("notes.txt", txt, false),
            entry("payload.bin", bin, false),
        ];
        let options = VzOptions {
            block_enabled: true,
            block_size_mib: 1,
            solid_data_size_mib: 4,
            extension_sort: true,
            ..VzOptions::default()
        };
        let plan = build_plan(&inputs, &options).unwrap();
        assert_eq!(plan.blocks.len(), 2);
        assert!(
            plan.blocks[0]
                .parts
                .iter()
                .all(|part| part.extension == "bin")
        );
        assert!(
            plan.blocks[1]
                .parts
                .iter()
                .all(|part| part.extension == "txt")
        );
    }

    #[test]
    fn extension_boundaries_keep_a_group_that_fits_one_block_together() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("payload.bin");
        let txt = temp.path().join("notes.txt");
        std::fs::write(&bin, vec![3_u8; 300 * 1024]).unwrap();
        std::fs::write(&txt, vec![4_u8; 200 * 1024]).unwrap();
        let inputs = vec![
            entry("notes.txt", txt, false),
            entry("payload.bin", bin, false),
        ];
        let options = VzOptions {
            block_enabled: true,
            block_size_mib: 1,
            solid_data_size_mib: 4,
            extension_sort: true,
            ..VzOptions::default()
        };
        let plan = build_plan(&inputs, &options).unwrap();
        assert_eq!(plan.blocks.len(), 1);
        assert_eq!(plan.blocks[0].raw_size, 500 * 1024);
    }

    #[test]
    fn automatic_block_candidates_respect_the_solid_group_cap() {
        let options = VzOptions {
            solid_data_size_mib: 48,
            block_size_mib: 100,
            ..VzOptions::default()
        };
        let candidates = candidate_block_sizes(&options, 100 * MIB);
        assert_eq!(candidates, vec![1, 2, 4, 8, 16, 32, 48]);
    }
    #[test]
    fn extension_sort_changes_stream_order_and_offsets() {
        let temp = tempfile::tempdir().unwrap();
        let txt = temp.path().join("notes.txt");
        let bin = temp.path().join("data.bin");
        std::fs::write(&txt, vec![1_u8; 600]).unwrap();
        std::fs::write(&bin, vec![2_u8; 600]).unwrap();
        let inputs = vec![
            entry("notes.txt", txt, false),
            entry("data.bin", bin, false),
        ];
        let options = VzOptions {
            block_enabled: true,
            extension_sort: true,
            solid_data_size_mib: 1,
            ..VzOptions::default()
        };
        let plan = build_plan(&inputs, &options).unwrap();
        assert_eq!(plan.total_raw_size, 1200);
        assert_eq!(plan.blocks.len(), 1);
        assert_eq!(
            plan.blocks[0].parts[0].source.file_name().unwrap(),
            "data.bin"
        );
        assert_eq!(
            plan.blocks[0].parts[1].source.file_name().unwrap(),
            "notes.txt"
        );
        assert_eq!(plan.entries[0].data_offset, 600);
        assert_eq!(plan.entries[1].data_offset, 0);
    }
}
