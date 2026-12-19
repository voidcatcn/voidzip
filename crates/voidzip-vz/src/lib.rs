//! Official Rust library for the VoidZip VZ archive format.
//!
//! The crate supports VZ v2 creation and reading, backwards-compatible VZ v1
//! decoding, block-level codec selection, extension-aware solid planning,
//! BCJ/BCJ2/Delta preprocessing filters, and automatic block-size
//! recommendation.
//!
//! # Example
//!
//! ```no_run
//! use std::path::PathBuf;
//! use voidzip_vz::{VzOptions, create_archive, extract_archive, read_archive, verify_archive};
//!
//! # fn main() -> voidzip_vz::Result<()> {
//! let options = VzOptions::default();
//! let report = create_archive(&[PathBuf::from("input")], "output.vz", &options)?;
//! let summary = read_archive("output.vz")?;
//! verify_archive("output.vz")?;
//! extract_archive("output.vz", "restore")?;
//! # let _ = (report, summary);
//! # Ok(())
//! # }
//! ```
#![forbid(unsafe_code)]

mod codec;
mod filter;
mod input;
mod planner;

pub mod format;
pub mod options;

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use format::{
    CODEC_BITS, HEADER_LEN, MAX_BLOCK_RAW_SIZE, MAX_INDEX_SIZE, build_archive_header, decode_index,
    encode_index, parse_archive_header,
};
use input::{InputEntry, collect_inputs, persist_temp_file};
use planner::{BlockSpec, VzPlan};
use thiserror::Error;

pub use format::{BlockRecord, EntryRecord, VzArchiveHeader, VzIndex};
pub use options::{
    ArchiveCodec, BLOCK_SIZE_PRESETS, BROTLI_LGWIN_PRESETS, DELTA_DISTANCE_PRESETS,
    DICTIONARY_SIZE_PRESETS, MEMORY_PRESETS, SOLID_SIZE_PRESETS, THREAD_PRESETS, VzOptions,
    VzSearchPreset, ZSTD_WINDOW_LOG_PRESETS,
};

/// Current crate version, synchronized with the VoidZip application.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors returned by the VZ library.
#[derive(Debug, Error)]
pub enum VzError {
    /// The archive container or compressed data is invalid.
    #[error("{0}")]
    Format(String),
    /// An archive entry path is unsafe or escapes the extraction root.
    #[error("压缩包条目路径不安全：{0}")]
    UnsafePath(String),
    /// A symbolic link was encountered while collecting inputs.
    #[error("符号链接暂不支持：{0}")]
    SymlinkUnsupported(PathBuf),
    /// The caller supplied invalid input or options.
    #[error("{0}")]
    InvalidInput(String),
    /// A filesystem operation failed.
    #[error("文件操作失败：{0}")]
    Io(#[from] std::io::Error),
}

/// Convenience result type for VZ operations.
pub type Result<T> = std::result::Result<T, VzError>;

/// One entry stored in a VZ archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VzEntry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub modified_unix_secs: i64,
}

/// Metadata and entries read from a VZ archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VzArchiveSummary {
    pub version: u16,
    pub block_count: usize,
    pub file_name: String,
    pub archive_size: u64,
    pub entry_count: usize,
    pub file_count: usize,
    pub total_size: u64,
    pub compressed_data_size: u64,
    pub entries: Vec<VzEntry>,
}

/// Result of creating a VZ archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VzCreateReport {
    pub entry_count: usize,
    pub block_count: usize,
    pub codec_table_bytes: usize,
    pub algorithm: String,
    pub archive_size: u64,
}

/// Result of automatic VZ block-size recommendation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VzBlockSizeRecommendation {
    pub block_size_mib: u64,
    pub screened_archive_size: u64,
    pub block_count: usize,
    pub codec_table_bytes: usize,
    pub compared_candidates: usize,
}

struct CompressedBlockFile {
    index: usize,
    logical_offset: u64,
    raw_size: u64,
    filtered_size: Option<u64>,
    raw_crc32: u32,
    stored_crc32: u32,
    codec: ArchiveCodec,
    stored: bool,
    filter: filter::FilterFlags,
    delta_distance: u16,
    codec_prop: u8,
    stored_size: u64,
    file_path: PathBuf,
}

struct BlockChoice {
    codec: ArchiveCodec,
    stored: bool,
    filter: filter::FilterFlags,
    filtered_size: Option<u64>,
    delta_distance: u16,
    codec_prop: u8,
    bytes: Vec<u8>,
}

struct CreatedVz {
    entry_count: usize,
    algorithm: String,
    block_count: usize,
    codec_table_bytes: usize,
}

/// Create a VZ v2 archive from filesystem paths.
///
/// The output is written through a same-directory temporary file and atomically
/// replaces `destination` only after all blocks, index and header are complete.
pub fn create_archive(
    inputs: &[PathBuf],
    destination: impl AsRef<Path>,
    options: &VzOptions,
) -> Result<VzCreateReport> {
    if inputs.is_empty() {
        return Err(VzError::InvalidInput("请至少选择一个文件或文件夹".into()));
    }
    let destination = destination.as_ref();
    let entries = collect_inputs(inputs)?;
    let created = create_entry_archive(&entries, destination, options)?;
    let archive_size = destination.metadata()?.len();
    Ok(VzCreateReport {
        entry_count: created.entry_count,
        block_count: created.block_count,
        codec_table_bytes: created.codec_table_bytes,
        algorithm: created.algorithm,
        archive_size,
    })
}

fn create_entry_archive(
    entries: &[InputEntry],
    destination: &Path,
    options: &VzOptions,
) -> Result<CreatedVz> {
    let options = options.normalized();
    options.validate().map_err(VzError::Format)?;
    let plan = planner::build_plan(entries, &options)?;
    validate_platform_path_collisions(&plan.entries)?;
    let planned_total = plan.blocks.iter().try_fold(0_u64, |total, block| {
        total
            .checked_add(block.raw_size)
            .ok_or_else(|| VzError::Format("VZ 规划块总大小溢出".into()))
    })?;
    if planned_total != plan.total_raw_size {
        return Err(VzError::Format("VZ 规划块总大小不一致".into()));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let block_temp = tempfile::Builder::new()
        .prefix(".voidzip-vz-blocks-")
        .tempdir_in(parent)?;

    let compressed = compress_blocks(&plan, &options, block_temp.path())?;
    let codec_table_bytes = CODEC_BITS
        .checked_mul(compressed.len())
        .ok_or_else(|| VzError::Format("VZ 算法表位数溢出".into()))?
        .div_ceil(8);
    let algorithm = describe_algorithm(&options, &compressed);

    let mut temporary = tempfile::Builder::new()
        .prefix(".voidzip-vz-")
        .tempfile_in(parent)?;
    {
        let file = temporary.as_file_mut();
        file.write_all(&[0_u8; HEADER_LEN])?;
        let mut records = Vec::with_capacity(compressed.len());
        let mut data_length = 0_u64;
        for block in &compressed {
            let stored_offset = data_length;
            let mut source = File::open(&block.file_path)?;
            let copied = std::io::copy(&mut source, file)?;
            if copied != block.stored_size {
                return Err(VzError::Format("VZ 临时块复制不完整".into()));
            }
            data_length = data_length
                .checked_add(copied)
                .ok_or_else(|| VzError::Format("VZ 数据区长度溢出".into()))?;
            records.push(BlockRecord {
                logical_offset: block.logical_offset,
                raw_size: block.raw_size,
                stored_offset,
                stored_size: block.stored_size,
                raw_crc32: block.raw_crc32,
                stored_crc32: block.stored_crc32,
                codec: block.codec,
                stored: block.stored,
                filter_bcj2: block.filter.bcj2,
                filtered_size: block.filtered_size,
                filter_bcj_arch: block.filter.bcj_arch,
                bcj2_split: block.filter.bcj2_split,
                filter_delta: block.filter.delta,
                delta_distance: block.delta_distance,
                codec_prop: block.codec_prop,
            });
        }

        let index_offset = (HEADER_LEN as u64)
            .checked_add(data_length)
            .ok_or_else(|| VzError::Format("VZ 索引偏移溢出".into()))?;
        let index_bytes = encode_index(&options, &records, &plan.entries)?;
        if index_bytes.len() as u64 > MAX_INDEX_SIZE {
            return Err(VzError::Format("VZ 索引超过格式大小上限".into()));
        }
        file.write_all(&index_bytes)?;
        let header = build_archive_header(&options, data_length, index_offset, &index_bytes)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
    }
    persist_temp_file(temporary, destination)?;

    Ok(CreatedVz {
        entry_count: entries.len(),
        algorithm,
        block_count: compressed.len(),
        codec_table_bytes,
    })
}

fn compress_blocks(
    plan: &VzPlan,
    options: &VzOptions,
    block_temp_path: &Path,
) -> Result<Vec<CompressedBlockFile>> {
    let max_block = plan
        .blocks
        .iter()
        .map(|block| block.raw_size)
        .max()
        .unwrap_or(0);
    let parallel_limit = options.effective_workers(max_block);
    let auto_codec = options.effective_auto_block_codec();
    let candidate_count = if auto_codec {
        options.search_preset.codecs().len().max(1)
    } else {
        1
    };
    let desired_candidate_threads = candidate_count.min(parallel_limit).max(1);
    let worker_count = if auto_codec {
        (parallel_limit / desired_candidate_threads)
            .max(1)
            .min(plan.blocks.len().max(1))
    } else {
        parallel_limit.min(plan.blocks.len().max(1))
    };
    let candidate_threads = if auto_codec {
        (parallel_limit / worker_count).max(1)
    } else {
        1
    };
    // Candidate algorithms already run in parallel. LZMA2 stays single-stream
    // during automatic selection to preserve the smallest size; fixed-codec
    // single-block jobs may still use its internal worker pool.
    let intra_workers = if auto_codec {
        1
    } else if plan.blocks.len() <= 1 {
        parallel_limit
    } else {
        1
    };

    let (sender, receiver) = mpsc::channel::<(usize, Result<CompressedBlockFile>)>();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let sender = sender.clone();
            let blocks = &plan.blocks;
            let next = &next;
            scope.spawn(move || {
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(spec) = blocks.get(index) else {
                            break;
                        };
                        let result = process_block(
                            spec,
                            options,
                            candidate_threads,
                            intra_workers,
                            block_temp_path,
                        );
                        let failed = result.is_err();
                        let _ = sender.send((spec.index, result));
                        if failed {
                            break;
                        }
                    }
                }))
                .is_err();
                if panicked {
                    let _ = sender.send((
                        usize::MAX,
                        Err(VzError::Format("VZ 压缩工作线程异常终止".into())),
                    ));
                }
            });
        }
    });
    drop(sender);

    let mut collected: Vec<Option<CompressedBlockFile>> =
        (0..plan.blocks.len()).map(|_| None).collect();
    for (index, result) in receiver {
        let block = result?;
        if index >= collected.len() || block.index != index {
            return Err(VzError::Format("VZ 压缩块索引无效".into()));
        }
        collected[index] = Some(block);
    }
    collected
        .into_iter()
        .map(|block| block.ok_or_else(|| VzError::Format("VZ 压缩块缺失".into())))
        .collect()
}

fn process_block(
    spec: &BlockSpec,
    options: &VzOptions,
    candidate_threads: usize,
    intra_workers: usize,
    block_temp_path: &Path,
) -> Result<CompressedBlockFile> {
    let raw = planner::read_block(spec)?;
    let raw_crc32 = crc32fast::hash(&raw);
    let choice =
        choose_block_compression(raw, spec.hints, options, candidate_threads, intra_workers)?;
    let stored_crc32 = crc32fast::hash(&choice.bytes);
    let stored_size = u64::try_from(choice.bytes.len())
        .map_err(|_| VzError::Format("VZ 压缩块大小超出平台限制".into()))?;
    let file_path = block_temp_path.join(format!("block-{:010}.bin", spec.index));
    std::fs::write(&file_path, &choice.bytes)?;
    Ok(CompressedBlockFile {
        index: spec.index,
        logical_offset: spec.logical_offset,
        raw_size: spec.raw_size,
        filtered_size: choice.filtered_size,
        raw_crc32,
        stored_crc32,
        codec: choice.codec,
        stored: choice.stored,
        filter: choice.filter,
        delta_distance: choice.delta_distance,
        codec_prop: choice.codec_prop,
        stored_size,
        file_path,
    })
}

fn choose_block_compression(
    raw: Vec<u8>,
    hints: filter::BlockHints,
    options: &VzOptions,
    candidate_threads: usize,
    intra_workers: usize,
) -> Result<BlockChoice> {
    let auto_codec = options.effective_auto_block_codec();
    let codecs: Vec<ArchiveCodec> = if auto_codec {
        options.search_preset.codecs().to_vec()
    } else {
        vec![options.archive_codec]
    };
    let filters = filter::filter_candidates(options, hints);
    let raw_len = raw.len();

    let mut last_error: Option<VzError> = None;
    let mut filtered_inputs: Vec<(filter::FilterFlags, Option<filter::FilteredBlock>)> =
        Vec::with_capacity(filters.len());
    for filter_flags in filters {
        if filter_flags.is_none() {
            filtered_inputs.push((filter_flags, None));
        } else {
            match filter::apply_filters(&raw, filter_flags, options.delta_distance) {
                Ok(data) => filtered_inputs.push((filter_flags, Some(data))),
                Err(error) => last_error = Some(error),
            }
        }
    }

    let mut tasks = Vec::with_capacity(filtered_inputs.len() * codecs.len());
    for (filter_flags, filtered) in &filtered_inputs {
        let (input, filtered_size) = match filtered {
            None => (CandidateInput::Whole(raw.as_slice()), None),
            Some(filter::FilteredBlock::Whole(bytes)) => {
                let filtered_size = if filter_flags.bcj2 && !filter_flags.bcj2_split {
                    Some(bytes.len() as u64)
                } else {
                    None
                };
                (CandidateInput::Whole(bytes.as_slice()), filtered_size)
            }
            Some(filter::FilteredBlock::Bcj2(streams)) => {
                (CandidateInput::Bcj2(streams.as_slice()), None)
            }
        };
        for &codec in &codecs {
            tasks.push(CandidateTask {
                codec,
                filter: *filter_flags,
                filtered_size,
                delta_distance: if filter_flags.delta {
                    options.delta_distance
                } else {
                    0
                },
                input,
            });
        }
    }

    let state = SelectionState {
        best: Mutex::new(None),
        limit: Arc::new(AtomicUsize::new(raw_len.max(1))),
    };
    let outcome = run_candidate_tasks(&tasks, options, candidate_threads, intra_workers, &state);
    let best = state
        .best
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(best) = best {
        return Ok(best);
    }
    if !outcome.finished
        && !outcome.cancelled
        && let Some(error) = outcome.error.or(last_error)
    {
        return Err(error);
    }

    let mut raw = raw;
    raw.shrink_to_fit();
    Ok(BlockChoice {
        codec: options.archive_codec,
        stored: true,
        filter: filter::FilterFlags::NONE,
        filtered_size: None,
        delta_distance: 0,
        codec_prop: 0,
        bytes: raw,
    })
}

struct SelectionState {
    best: Mutex<Option<BlockChoice>>,
    limit: Arc<AtomicUsize>,
}

#[derive(Clone, Copy)]
enum CandidateInput<'a> {
    Whole(&'a [u8]),
    Bcj2(&'a [Vec<u8>]),
}

#[derive(Clone, Copy)]
struct CandidateTask<'a> {
    codec: ArchiveCodec,
    filter: filter::FilterFlags,
    filtered_size: Option<u64>,
    delta_distance: u16,
    input: CandidateInput<'a>,
}

#[derive(Default)]
struct RoundOutcome {
    finished: bool,
    cancelled: bool,
    error: Option<VzError>,
}

fn run_candidate_tasks(
    tasks: &[CandidateTask<'_>],
    options: &VzOptions,
    candidate_threads: usize,
    intra_workers: usize,
    state: &SelectionState,
) -> RoundOutcome {
    let workers = candidate_threads.min(tasks.len()).max(1);
    let next_task = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_task = &next_task;
            handles.push(scope.spawn(move || -> RoundOutcome {
                let mut outcome = RoundOutcome::default();
                loop {
                    let index = next_task.fetch_add(1, Ordering::Relaxed);
                    let Some(&task) = tasks.get(index) else {
                        break;
                    };
                    let encoded = match task.input {
                        CandidateInput::Whole(data) => codec::encode_with_limit(
                            task.codec,
                            data,
                            options,
                            intra_workers,
                            Arc::clone(&state.limit),
                        ),
                        CandidateInput::Bcj2(streams) => codec::encode_bcj2_split_with_limit(
                            task.codec,
                            streams,
                            options,
                            intra_workers,
                            Arc::clone(&state.limit),
                        ),
                    };
                    match encoded {
                        Ok(codec::EncodeOutcome::Finished { bytes, codec_prop }) => {
                            let mut guard = state
                                .best
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if guard
                                .as_ref()
                                .is_none_or(|current| bytes.len() < current.bytes.len())
                            {
                                let size = bytes.len();
                                *guard = Some(BlockChoice {
                                    codec: task.codec,
                                    stored: false,
                                    filter: task.filter,
                                    filtered_size: task.filtered_size,
                                    delta_distance: task.delta_distance,
                                    codec_prop,
                                    bytes,
                                });
                                state.limit.store(size, Ordering::Release);
                            }
                            outcome.finished = true;
                        }
                        Ok(codec::EncodeOutcome::Cancelled) => {
                            outcome.cancelled = true;
                        }
                        Err(error) => {
                            outcome.error = Some(error);
                        }
                    }
                }
                outcome
            }));
        }

        let mut combined = RoundOutcome::default();
        for handle in handles {
            match handle.join() {
                Ok(outcome) => {
                    combined.finished |= outcome.finished;
                    combined.cancelled |= outcome.cancelled;
                    if combined.error.is_none() {
                        combined.error = outcome.error;
                    }
                }
                Err(_) => {
                    combined.error = Some(VzError::Format("VZ 自动选码工作线程异常终止".into()));
                }
            }
        }
        combined
    })
}
fn describe_algorithm(options: &VzOptions, blocks: &[CompressedBlockFile]) -> String {
    if options.effective_auto_block_codec() && !blocks.is_empty() {
        let mut unique = Vec::new();
        for block in blocks {
            if !unique.contains(&block.codec) {
                unique.push(block.codec);
            }
        }
        let labels = unique
            .into_iter()
            .map(ArchiveCodec::label)
            .collect::<Vec<_>>()
            .join("/");
        format!(
            "VZ {} 自动块 · {labels}（{} 块）",
            options.search_preset.label(),
            blocks.len()
        )
    } else {
        format!(
            "VZ · {}（{} 块）",
            options.archive_codec.label(),
            blocks.len()
        )
    }
}

/// Read archive metadata and list its entries without decompressing blocks.
pub fn read_archive(path: impl AsRef<Path>) -> Result<VzArchiveSummary> {
    let path = path.as_ref();
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let header = read_header(&mut file, file_len)?;
    let index = read_index(&mut file, &header, file_len)?;
    let mut entries: Vec<VzEntry> = index
        .entries
        .iter()
        .map(|entry| VzEntry {
            path: entry.path.clone(),
            size: entry.size,
            is_dir: entry.is_dir,
            modified_unix_secs: entry.modified_unix_secs,
        })
        .collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let file_count = entries.iter().filter(|entry| !entry.is_dir).count();
    let total_size = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .fold(0_u64, u64::saturating_add);
    Ok(VzArchiveSummary {
        version: header.version,
        block_count: index.blocks.len(),
        file_name: display_file_name(path),
        archive_size: file_len,
        entry_count: entries.len(),
        file_count,
        total_size,
        compressed_data_size: header.data_length,
        entries,
    })
}

/// Decode every block and verify stored/raw CRC32 checksums without writing files.
pub fn verify_archive(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    let mut archive = File::open(path)?;
    let file_len = archive.metadata()?.len();
    let header = read_header(&mut archive, file_len)?;
    let index = read_index(&mut archive, &header, file_len)?;
    validate_platform_path_collisions(&index.entries)?;
    for block in &index.blocks {
        let _ = decode_block(&mut archive, block, &index.options)?;
    }
    Ok(())
}

/// Extract a VZ archive into `destination`.
pub fn extract_archive(path: impl AsRef<Path>, destination: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    let destination = destination.as_ref();
    let mut archive = File::open(path)?;
    let file_len = archive.metadata()?.len();
    let header = read_header(&mut archive, file_len)?;
    let index = read_index(&mut archive, &header, file_len)?;
    validate_platform_path_collisions(&index.entries)?;
    std::fs::create_dir_all(destination)?;

    let mut file_ranges = Vec::new();
    for (entry_index, entry) in index.entries.iter().enumerate() {
        let output = destination.join(&entry.path);
        if entry.is_dir {
            std::fs::create_dir_all(&output)?;
        } else if entry.size == 0 {
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent)?;
            }
            File::create(&output)?;
            restore_modified_time(&output, entry.modified_unix_secs);
        } else {
            let end = entry
                .data_offset
                .checked_add(entry.size)
                .ok_or_else(|| VzError::Format("VZ 条目数据范围溢出".into()))?;
            file_ranges.push(FileRange {
                entry_index,
                start: entry.data_offset,
                end,
            });
        }
    }
    file_ranges.sort_unstable_by_key(|range| range.start);

    let mut opened_files: HashMap<usize, File> = HashMap::with_capacity(file_ranges.len());
    let mut range_cursor = 0_usize;
    for block in &index.blocks {
        let raw = decode_block(&mut archive, block, &index.options)?;
        let block_start = block.logical_offset;
        let block_end = block_start
            .checked_add(block.raw_size)
            .ok_or_else(|| VzError::Format("VZ 块结束偏移溢出".into()))?;
        while range_cursor < file_ranges.len() && file_ranges[range_cursor].end <= block_start {
            range_cursor += 1;
        }

        let mut range_index = range_cursor;
        while range_index < file_ranges.len() && file_ranges[range_index].start < block_end {
            let range = &file_ranges[range_index];
            let start = range.start.max(block_start);
            let end = range.end.min(block_end);
            if start < end {
                let entry = &index.entries[range.entry_index];
                let output = destination.join(&entry.path);
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    opened_files.entry(range.entry_index)
                {
                    if let Some(parent) = output.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let file = OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .open(&output)?;
                    slot.insert(file);
                }
                let raw_start = usize::try_from(start - block_start)
                    .map_err(|_| VzError::Format("VZ 解压数据偏移溢出".into()))?;
                let raw_end = usize::try_from(end - block_start)
                    .map_err(|_| VzError::Format("VZ 解压数据偏移溢出".into()))?;
                let file = opened_files
                    .get_mut(&range.entry_index)
                    .ok_or_else(|| VzError::Format("VZ 输出文件状态丢失".into()))?;
                file.write_all(&raw[raw_start..raw_end])?;
            }
            range_index += 1;
        }
    }

    for (entry_index, file) in &mut opened_files {
        file.flush()?;
        let _ = entry_index;
    }
    if opened_files.len() != file_ranges.len() {
        return Err(VzError::Format("VZ 条目数据未能完整解压".into()));
    }
    drop(opened_files);
    for entry in &index.entries {
        if !entry.is_dir {
            restore_modified_time(&destination.join(&entry.path), entry.modified_unix_secs);
        }
    }
    Ok(())
}

fn validate_platform_path_collisions(entries: &[format::EntryRecord]) -> Result<()> {
    if !(cfg!(windows) || cfg!(target_os = "macos")) {
        return Ok(());
    }
    let mut seen = HashSet::with_capacity(entries.len());
    for entry in entries {
        let key = entry.path.to_lowercase();
        if !seen.insert(key) {
            return Err(VzError::Format(format!(
                "VZ 条目路径在当前文件系统上大小写冲突：{}",
                entry.path
            )));
        }
    }
    Ok(())
}
struct FileRange {
    entry_index: usize,
    start: u64,
    end: u64,
}

fn read_header(file: &mut File, file_len: u64) -> Result<VzArchiveHeader> {
    let mut bytes = [0_u8; HEADER_LEN];
    file.read_exact(&mut bytes)?;
    parse_archive_header(&bytes, file_len)
}

fn read_index(file: &mut File, header: &VzArchiveHeader, file_len: u64) -> Result<VzIndex> {
    let len = usize::try_from(header.index_length)
        .map_err(|_| VzError::Format("VZ 索引超过平台可寻址大小".into()))?;
    if len > MAX_INDEX_SIZE as usize {
        return Err(VzError::Format("VZ 索引超过大小上限".into()));
    }
    file.seek(SeekFrom::Start(header.index_offset))?;
    let mut bytes = vec![0_u8; len];
    file.read_exact(&mut bytes)?;
    decode_index(&bytes, header, file_len)
}

fn decode_block(archive: &mut File, block: &BlockRecord, options: &VzOptions) -> Result<Vec<u8>> {
    if block.stored_size > block.raw_size || block.raw_size > MAX_BLOCK_RAW_SIZE {
        return Err(VzError::Format("VZ 块大小不满足安全上限".into()));
    }
    let stored_len = usize::try_from(block.stored_size)
        .map_err(|_| VzError::Format("VZ 存储块超过平台可寻址大小".into()))?;
    archive.seek(SeekFrom::Start(block.stored_offset))?;
    let mut stored = vec![0_u8; stored_len];
    archive.read_exact(&mut stored)?;
    if crc32fast::hash(&stored) != block.stored_crc32 {
        return Err(VzError::Format("VZ 块存储数据 CRC32 校验失败".into()));
    }

    let raw = if block.stored {
        stored
    } else if block.filter_bcj2 && block.bcj2_split {
        let streams = codec::decode_bcj2_split_streams(
            block.codec,
            &stored,
            block.raw_size,
            options,
            block.codec_prop,
        )?;
        let after_bcj2 = filter::undo_bcj2_streams(&streams, block.raw_size)?;
        if block.filter_delta {
            filter::delta_decode(&after_bcj2, usize::from(block.delta_distance))?
        } else {
            after_bcj2
        }
    } else {
        let filtered = if block.filter_bcj2 {
            match block.filtered_size {
                Some(filtered_size) => codec::decode(
                    block.codec,
                    &stored,
                    filtered_size,
                    options,
                    block.codec_prop,
                )?,
                None => codec::decode_bcj2_payload_legacy(
                    block.codec,
                    &stored,
                    block.raw_size,
                    options,
                    block.codec_prop,
                )?,
            }
        } else {
            codec::decode(
                block.codec,
                &stored,
                block.raw_size,
                options,
                block.codec_prop,
            )?
        };
        let flags = filter::FilterFlags {
            bcj2: block.filter_bcj2,
            bcj2_split: false,
            bcj_arch: block.filter_bcj_arch,
            delta: block.filter_delta,
        };
        filter::undo_filters(filtered, block.raw_size, flags, block.delta_distance)?
    };
    if crc32fast::hash(&raw) != block.raw_crc32 {
        return Err(VzError::Format("VZ 块原始数据 CRC32 校验失败".into()));
    }
    Ok(raw)
}

/// Compare candidate block sizes by actual archive size. Because the final
/// archive contains the 3-bit codec table and block index, the chosen size
/// optimizes compression gain and per-block accounting bytes together.
pub fn recommend_block_size(
    inputs: &[PathBuf],
    options: &VzOptions,
) -> Result<VzBlockSizeRecommendation> {
    if inputs.is_empty() {
        return Err(VzError::InvalidInput("请先添加要压缩的文件或文件夹".into()));
    }
    let options = options.normalized();
    let entries = collect_inputs(inputs)?;
    let total_raw = planner::total_raw_size_from_inputs(&entries)?;
    let mut candidates = planner::candidate_block_sizes(&options, total_raw);
    let temp = tempfile::Builder::new()
        .prefix(".voidzip-vz-auto-")
        .tempdir()?;
    let max_screen_block = candidates
        .iter()
        .copied()
        .max()
        .unwrap_or(1)
        .saturating_mul(1024 * 1024);
    let proxy_parallel = options
        .effective_workers(max_screen_block)
        .min(candidates.len())
        .max(1);
    let per_screen_memory = (u64::from(options.memory_mib) / proxy_parallel as u64)
        .max(u64::from(options::MIN_MEMORY_MIB)) as u32;
    let per_screen_threads = (u32::from(options.threads) / proxy_parallel as u32).max(1) as u16;
    let screen_options = VzOptions {
        auto_block_codec: false,
        archive_codec: ArchiveCodec::Lzma2,
        compression_level: options.compression_level.min(6),
        memory_mib: per_screen_memory,
        threads: per_screen_threads,
        ..options
    }
    .normalized();

    let initial_candidates = candidates.clone();
    let mut screened = evaluate_block_size_candidates(
        &entries,
        temp.path(),
        &candidates,
        &screen_options,
        proxy_parallel,
    )?;
    screened.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)));
    let initial_result = *screened
        .first()
        .ok_or_else(|| VzError::Format("没有可用的 VZ 块大小筛选结果".into()))?;
    let initial_best = initial_result.0;
    // LZMA2 proxy differences below 0.1% are codec-mix noise: a refined split
    // can look slightly better under LZMA2 while the full TOP4 preset favors
    // the original power-of-two boundary. Require a clear gain before moving.
    let required_refinement_gain = (initial_result.1 / 1024).max(4096);
    let initial_position = initial_candidates
        .iter()
        .position(|size| *size == initial_best)
        .unwrap_or(0);
    let lower_neighbor = if initial_position > 0 {
        initial_candidates[initial_position - 1]
    } else {
        1
    };
    let upper_neighbor = initial_candidates
        .get(initial_position + 1)
        .copied()
        .unwrap_or(initial_best);
    let upper_limit = initial_candidates
        .last()
        .copied()
        .unwrap_or(1)
        .min(
            options
                .solid_data_size_mib
                .clamp(1, options::MAX_SOLID_SIZE_MIB),
        )
        .min(options::MAX_BLOCK_SIZE_MIB);

    let mut refined_sizes = Vec::new();
    for delta in [-4_i64, -2, -1, 1, 2, 4] {
        let Some(candidate) = initial_best.checked_add_signed(delta) else {
            continue;
        };
        if candidate >= 1 && candidate <= upper_limit && !candidates.contains(&candidate) {
            refined_sizes.push(candidate);
        }
    }
    if initial_best > lower_neighbor + 1 {
        refined_sizes.push((lower_neighbor + initial_best) / 2);
    }
    if upper_neighbor > initial_best + 1 {
        refined_sizes.push((initial_best + upper_neighbor) / 2);
    }
    refined_sizes.retain(|size| *size >= 1 && *size <= upper_limit && !candidates.contains(size));
    refined_sizes.sort_unstable();
    refined_sizes.dedup();

    let mut chosen = initial_result;
    if !refined_sizes.is_empty() {
        candidates.extend(refined_sizes.iter().copied());
        let refined = evaluate_block_size_candidates(
            &entries,
            temp.path(),
            &refined_sizes,
            &screen_options,
            proxy_parallel,
        )?;
        if let Some(refined_best) = refined
            .iter()
            .copied()
            .min_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)))
            && refined_best.1.saturating_add(required_refinement_gain) <= initial_result.1
        {
            chosen = refined_best;
        }
    }

    build_block_size_recommendation(chosen, candidates.len())
}

fn build_block_size_recommendation(
    result: (u64, u64, usize, usize),
    compared_candidates: usize,
) -> Result<VzBlockSizeRecommendation> {
    let (block_size_mib, screened_archive_size, block_count, codec_table_bytes) = result;
    Ok(VzBlockSizeRecommendation {
        block_size_mib,
        screened_archive_size,
        block_count,
        codec_table_bytes,
        compared_candidates,
    })
}
fn evaluate_block_size_candidates(
    entries: &[InputEntry],
    temp_path: &Path,
    sizes: &[u64],
    screen_options: &VzOptions,
    proxy_parallel: usize,
) -> Result<Vec<(u64, u64, usize, usize)>> {
    let workers = proxy_parallel.min(sizes.len()).max(1);
    let next_candidate = AtomicUsize::new(0);
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let sender = sender.clone();
            let next_candidate = &next_candidate;
            scope.spawn(move || {
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    loop {
                        let index = next_candidate.fetch_add(1, Ordering::Relaxed);
                        let Some(&size_mib) = sizes.get(index) else {
                            break;
                        };
                        let candidate_options = VzOptions {
                            block_enabled: true,
                            block_size_mib: size_mib,
                            ..*screen_options
                        }
                        .normalized();
                        let candidate_path = temp_path.join(format!("screen-{size_mib}.vz"));
                        let result =
                            create_entry_archive(entries, &candidate_path, &candidate_options)
                                .and_then(|created| {
                                    let archive_size = candidate_path.metadata()?.len();
                                    std::fs::remove_file(&candidate_path)?;
                                    Ok((
                                        candidate_options.block_size_mib,
                                        archive_size,
                                        created.block_count,
                                        created.codec_table_bytes,
                                    ))
                                });
                        let failed = result.is_err();
                        let _ = sender.send(result);
                        if failed {
                            break;
                        }
                    }
                }))
                .is_err();
                if panicked {
                    let _ =
                        sender.send(Err(VzError::Format("VZ 自动块大小筛选线程异常终止".into())));
                }
            });
        }
    });
    drop(sender);
    let mut results = Vec::with_capacity(sizes.len());
    for result in receiver {
        results.push(result?);
    }
    Ok(results)
}
fn restore_modified_time(path: &Path, unix_seconds: i64) {
    let Ok(seconds) = u64::try_from(unix_seconds) else {
        return;
    };
    let Ok(file) = OpenOptions::new().write(true).open(path) else {
        return;
    };
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    let _ = file.set_times(std::fs::FileTimes::new().set_modified(time));
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    fn write_fixture(root: &Path) {
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("hello.txt"), b"hello from VZ").unwrap();
        let mut executable = Vec::new();
        executable.extend_from_slice(b"MZ");
        for index in 0..4096_u32 {
            executable.push(0xE8);
            executable.extend_from_slice(&index.wrapping_mul(13).to_le_bytes());
        }
        std::fs::write(root.join("sample.exe"), executable).unwrap();
        std::fs::write(root.join("nested/data.bin"), vec![7_u8; 8192]).unwrap();
        std::fs::create_dir_all(root.join("empty-dir")).unwrap();
    }

    #[test]
    fn vz_round_trip_auto_blocks_filters_and_directories() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        write_fixture(&source);
        let archive = temp.path().join("result.vz");
        let report = create_archive(
            std::slice::from_ref(&source),
            &archive,
            &VzOptions::default(),
        )
        .unwrap();
        assert!(report.entry_count >= 4);
        assert!(report.block_count >= 1);
        assert!(report.archive_size > 0);

        let summary = read_archive(&archive).unwrap();
        assert_eq!(summary.version, format::VERSION);
        assert_eq!(summary.block_count, report.block_count);
        assert_eq!(summary.archive_size, report.archive_size);
        assert!(summary.compressed_data_size > 0);
        assert!(
            summary
                .entries
                .iter()
                .any(|entry| entry.path == "source/hello.txt")
        );
        assert!(
            summary
                .entries
                .iter()
                .any(|entry| entry.path == "source/empty-dir")
        );

        let output = temp.path().join("output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(
            std::fs::read(output.join("source/hello.txt")).unwrap(),
            b"hello from VZ"
        );
        assert_eq!(
            std::fs::read(output.join("source/nested/data.bin")).unwrap(),
            vec![7_u8; 8192]
        );
        assert!(output.join("source/empty-dir").is_dir());
    }

    #[test]
    fn merged_bcj2_decode_supports_v2_filtered_size_and_legacy_payload() {
        let temp = tempdir().unwrap();
        let input: Vec<u8> = (0..4096_u32)
            .flat_map(|index| {
                let mut bytes = Vec::with_capacity(6);
                bytes.push(0x90);
                bytes.push(0xE8);
                bytes.extend_from_slice(&(index.wrapping_mul(19)).to_le_bytes());
                bytes
            })
            .collect();
        let payload = filter::encode_bcj2(&input).unwrap();
        let options = VzOptions {
            compression_level: 1,
            dictionary_size_mib: 1,
            memory_mib: 256,
            ppmd_order: 6,
            ..VzOptions::default()
        }
        .normalized();
        let limit = Arc::new(AtomicUsize::new(usize::MAX));
        let encoded =
            codec::encode_with_limit(ArchiveCodec::Lzma, &payload, &options, 1, limit).unwrap();
        let codec::EncodeOutcome::Finished {
            bytes: stored,
            codec_prop,
        } = encoded
        else {
            panic!("merged BCJ2 test payload was unexpectedly cancelled");
        };
        let archive = temp.path().join("merged.vz");
        let raw_crc32 = crc32fast::hash(&input);
        let stored_crc32 = crc32fast::hash(&stored);
        let raw_size = input.len() as u64;
        let stored_size = stored.len() as u64;
        let entries = vec![format::EntryRecord {
            path: "program.exe".into(),
            is_dir: false,
            size: raw_size,
            data_offset: 0,
            modified_unix_secs: 0,
        }];

        for filtered_size in [Some(payload.len() as u64), None] {
            let blocks = vec![BlockRecord {
                logical_offset: 0,
                raw_size,
                filtered_size,
                stored_offset: HEADER_LEN as u64,
                stored_size,
                raw_crc32,
                stored_crc32,
                codec: ArchiveCodec::Lzma,
                stored: false,
                filter_bcj2: true,
                filter_bcj_arch: 0,
                bcj2_split: false,
                filter_delta: false,
                delta_distance: 0,
                codec_prop,
            }];
            let mut index_blocks = blocks.clone();
            index_blocks[0].filtered_size = Some(payload.len() as u64);
            let index = format::encode_index_unchecked(&options, &index_blocks, &entries).unwrap();
            let index_offset = HEADER_LEN as u64 + stored_size;
            let header = build_archive_header(&options, stored_size, index_offset, &index).unwrap();
            let mut bytes = vec![0_u8; HEADER_LEN];
            bytes[..HEADER_LEN].copy_from_slice(&header);
            bytes.extend_from_slice(&stored);
            bytes.extend_from_slice(&index);
            std::fs::write(&archive, &bytes).unwrap();

            let mut file = File::open(&archive).unwrap();
            let block = BlockRecord {
                logical_offset: 0,
                raw_size,
                filtered_size,
                stored_offset: HEADER_LEN as u64,
                stored_size,
                raw_crc32,
                stored_crc32,
                codec: ArchiveCodec::Lzma,
                stored: false,
                filter_bcj2: true,
                filter_bcj_arch: 0,
                bcj2_split: false,
                filter_delta: false,
                delta_distance: 0,
                codec_prop,
            };
            assert_eq!(decode_block(&mut file, &block, &options).unwrap(), input);
        }
    }

    #[test]
    fn vz_supports_blocks_disabled_and_custom_codec() {
        let temp = tempdir().unwrap();
        let payload = temp.path().join("payload.txt");
        std::fs::write(&payload, b"voidzip custom codec ".repeat(2048)).unwrap();
        let archive = temp.path().join("custom.vz");
        let options = VzOptions {
            block_enabled: false,
            archive_codec: ArchiveCodec::Lzma2,
            block_size_mib: 1,
            solid_data_size_mib: 1,
            compression_level: 3,
            dictionary_size_mib: 1,
            ..VzOptions::default()
        };
        create_archive_with_options(&[payload], &archive, &options).unwrap();
        let summary = read_archive(&archive).unwrap();
        assert!(
            summary
                .entries
                .iter()
                .any(|entry| entry.path == "payload.txt")
        );
        let output = temp.path().join("custom-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(
            std::fs::read(output.join("payload.txt")).unwrap(),
            b"voidzip custom codec ".repeat(2048)
        );
    }

    #[test]
    fn vz_creates_multiple_blocks_and_valid_three_bit_table() {
        const MIB: usize = 1024 * 1024;
        let temp = tempdir().unwrap();
        let source = temp.path().join("multi.bin");
        let data: Vec<u8> = (0..(2 * MIB + 12_345))
            .map(|index| ((index / 13 + index / 257 * 3) % 251) as u8)
            .collect();
        std::fs::write(&source, &data).unwrap();
        let archive = temp.path().join("multi.vz");
        let options = VzOptions {
            block_enabled: true,
            block_size_mib: 1,
            auto_block_codec: true,
            solid_data_size_mib: 4,
            compression_level: 1,
            dictionary_size_mib: 1,
            threads: 2,
            memory_mib: 128,
            ..VzOptions::default()
        };
        create_archive_with_options(std::slice::from_ref(&source), &archive, &options).unwrap();

        let bytes = std::fs::read(&archive).unwrap();
        let header = parse_archive_header(&bytes[..HEADER_LEN], bytes.len() as u64).unwrap();
        let index = decode_index(
            &bytes[header.index_offset as usize..],
            &header,
            bytes.len() as u64,
        )
        .unwrap();
        assert_eq!(index.blocks.len(), 3);
        assert_eq!(format::codec_table_len_for(index.blocks.len()).unwrap(), 2);
        assert!(
            index
                .blocks
                .iter()
                .all(|block| block.stored_size <= block.raw_size)
        );

        let output = temp.path().join("multi-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(std::fs::read(output.join("multi.bin")).unwrap(), data);
    }

    #[test]
    fn single_block_lzma2_supports_multithreaded_encoding() {
        const MIB: usize = 1024 * 1024;
        let temp = tempdir().unwrap();
        let source = temp.path().join("large.bin");
        let data: Vec<u8> = (0..(2 * MIB + 333))
            .map(|index| ((index / 11 + index / 503) % 253) as u8)
            .collect();
        std::fs::write(&source, &data).unwrap();
        let archive = temp.path().join("large.vz");
        let options = VzOptions {
            block_enabled: true,
            block_size_mib: 4,
            auto_block_codec: false,
            archive_codec: ArchiveCodec::Lzma2,
            solid_data_size_mib: 64,
            compression_level: 1,
            dictionary_size_mib: 1,
            threads: 2,
            memory_mib: 256,
            ..VzOptions::default()
        };
        assert!(options.effective_workers(options.block_size_bytes()) >= 2);
        create_archive_with_options(std::slice::from_ref(&source), &archive, &options).unwrap();

        let output = temp.path().join("large-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(std::fs::read(output.join("large.bin")).unwrap(), data);
    }

    #[test]
    fn vz_rejects_path_traversal_after_recomputing_checksums() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("safe.txt");
        std::fs::write(&source, b"safe").unwrap();
        let archive = temp.path().join("tampered.vz");
        create_archive(
            std::slice::from_ref(&source),
            &archive,
            &VzOptions::default(),
        )
        .unwrap();
        let mut bytes = std::fs::read(&archive).unwrap();
        let file_len = bytes.len() as u64;
        let header = parse_archive_header(&bytes[..HEADER_LEN], file_len).unwrap();
        let mut index =
            decode_index(&bytes[header.index_offset as usize..], &header, file_len).unwrap();
        index.entries[0].path = "../x!".into();
        let index_bytes =
            format::encode_index_unchecked(&index.options, &index.blocks, &index.entries).unwrap();
        let new_header = build_archive_header(
            &index.options,
            header.data_length,
            header.index_offset,
            &index_bytes,
        )
        .unwrap();
        bytes.truncate(header.index_offset as usize);
        bytes[..HEADER_LEN].copy_from_slice(&new_header);
        bytes.extend_from_slice(&index_bytes);
        std::fs::write(&archive, bytes).unwrap();

        let output = temp.path().join("unsafe-output");
        let error = extract_archive(&archive, &output).unwrap_err();
        assert!(matches!(error, VzError::UnsafePath(_)));
        assert!(!temp.path().join("x!").exists());
    }

    #[test]
    fn vz_search_presets_round_trip_and_record_header_choice() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("preset.txt");
        let data = b"voidzip search preset data ".repeat(2048);
        std::fs::write(&source, &data).unwrap();
        for preset in [
            VzSearchPreset::Top2,
            VzSearchPreset::Top4,
            VzSearchPreset::Full,
        ] {
            let archive = temp.path().join(format!("preset-{}.vz", preset.label()));
            let options = VzOptions {
                block_enabled: true,
                block_size_mib: 1,
                solid_data_size_mib: 1,
                auto_block_codec: true,
                search_preset: preset,
                compression_level: 1,
                dictionary_size_mib: 1,
                ppmd_order: 6,
                threads: 4,
                memory_mib: 256,
                ..VzOptions::default()
            };
            let report =
                create_archive_with_options(std::slice::from_ref(&source), &archive, &options)
                    .unwrap();
            assert!(report.algorithm.contains(preset.label()));

            let bytes = std::fs::read(&archive).unwrap();
            let header = parse_archive_header(&bytes[..HEADER_LEN], bytes.len() as u64).unwrap();
            let index = decode_index(
                &bytes[header.index_offset as usize..],
                &header,
                bytes.len() as u64,
            )
            .unwrap();
            assert_eq!(index.options.search_preset, preset);
            assert_eq!(index.blocks.len(), 1);
            assert!(preset.codecs().contains(&index.blocks[0].codec));

            let output = temp.path().join(format!("preset-out-{}", preset.label()));
            extract_archive(&archive, &output).unwrap();
            assert_eq!(std::fs::read(output.join("preset.txt")).unwrap(), data);
        }
    }

    #[test]
    fn vz_auto_selection_falls_back_to_stored_for_incompressible_data() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("random.bin");
        let mut state = 0x1234_5678_u32;
        let data: Vec<u8> = (0..65_536)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state & 0xFF) as u8
            })
            .collect();
        std::fs::write(&source, &data).unwrap();
        let archive = temp.path().join("stored.vz");
        let options = VzOptions {
            block_enabled: true,
            block_size_mib: 1,
            solid_data_size_mib: 1,
            auto_block_codec: true,
            search_preset: VzSearchPreset::Top4,
            compression_level: 1,
            dictionary_size_mib: 1,
            threads: 4,
            memory_mib: 256,
            ..VzOptions::default()
        };
        create_archive_with_options(std::slice::from_ref(&source), &archive, &options).unwrap();

        let bytes = std::fs::read(&archive).unwrap();
        let header = parse_archive_header(&bytes[..HEADER_LEN], bytes.len() as u64).unwrap();
        let index = decode_index(
            &bytes[header.index_offset as usize..],
            &header,
            bytes.len() as u64,
        )
        .unwrap();
        assert_eq!(index.blocks.len(), 1);
        assert!(index.blocks[0].stored);

        let output = temp.path().join("stored-out");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(std::fs::read(output.join("random.bin")).unwrap(), data);
    }
    #[test]
    fn empty_inputs_are_rejected_by_public_api() {
        let temp = tempdir().unwrap();
        let archive = temp.path().join("empty.vz");
        let error = create_archive(&[], &archive, &VzOptions::default()).unwrap_err();
        assert!(matches!(error, VzError::InvalidInput(_)));
        assert!(!archive.exists());

        let error = recommend_block_size(&[], &VzOptions::default()).unwrap_err();
        assert!(matches!(error, VzError::InvalidInput(_)));
    }

    #[test]
    fn auto_block_size_recommendation_compares_candidates_and_table_bytes() {
        let temp = tempdir().unwrap();
        let file = temp.path().join("data.txt");
        std::fs::write(&file, b"auto block size data ".repeat(80_000)).unwrap();
        let options = VzOptions {
            compression_level: 1,
            dictionary_size_mib: 1,
            threads: 2,
            memory_mib: 128,
            ..VzOptions::default()
        };
        let recommendation = recommend_block_size(&[file], &options).unwrap();
        assert!(recommendation.block_size_mib >= 1);
        assert!(recommendation.screened_archive_size > 0);
        assert!(recommendation.block_count >= 1);
        assert!(recommendation.compared_candidates >= 2);

        assert_eq!(
            recommendation.codec_table_bytes,
            (recommendation.block_count * 3).div_ceil(8)
        );
    }

    fn create_archive_with_options(
        inputs: &[PathBuf],
        destination: &Path,
        options: &VzOptions,
    ) -> Result<VzCreateReport> {
        create_archive(inputs, destination, options)
    }
}
