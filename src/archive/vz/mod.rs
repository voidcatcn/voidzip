//! Native VZ v1 archive backend.

mod codec;
mod filter;
mod format;
mod options;
mod planner;

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use format::{
    BlockRecord, CODEC_BITS, HEADER_LEN, MAX_BLOCK_RAW_SIZE, MAX_INDEX_SIZE, VzArchiveHeader,
    VzIndex, build_archive_header, decode_index, encode_index, parse_archive_header,
};

use planner::{BlockSpec, VzPlan};

use crate::archive::{
    ArchiveEntry, ArchiveError, ArchiveFormat, ArchiveSummary, CreateDetails, InputEntry, Result,
    collect_inputs,
};

pub use options::{
    ArchiveCodec, BLOCK_SIZE_PRESETS, BROTLI_LGWIN_PRESETS, DELTA_DISTANCE_PRESETS,
    DICTIONARY_SIZE_PRESETS, MEMORY_PRESETS, SOLID_SIZE_PRESETS, THREAD_PRESETS, VzOptions,
    VzSearchPreset, ZSTD_WINDOW_LOG_PRESETS,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VzBlockSizeRecommendation {
    pub block_size_mib: u64,
    pub archive_size: u64,
    pub block_count: usize,
    pub codec_table_bytes: usize,
    pub compared_candidates: usize,
    pub verified_candidates: usize,
}

struct CompressedBlockFile {
    index: usize,
    logical_offset: u64,
    raw_size: u64,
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
    delta_distance: u16,
    codec_prop: u8,
    bytes: Vec<u8>,
}

struct CreatedVz {
    details: CreateDetails,
    block_count: usize,
    codec_table_bytes: usize,
}

pub(super) fn create_archive(
    inputs: &[PathBuf],
    destination: &Path,
    options: &VzOptions,
) -> Result<CreateDetails> {
    let entries = collect_inputs(inputs)?;
    create_entry_archive(&entries, destination, options).map(|created| created.details)
}

fn create_entry_archive(
    entries: &[InputEntry],
    destination: &Path,
    options: &VzOptions,
) -> Result<CreatedVz> {
    let options = options.normalized();
    options.validate().map_err(ArchiveError::Vz)?;
    let plan = planner::build_plan(entries, &options)?;
    validate_platform_path_collisions(&plan.entries)?;
    let planned_total = plan.blocks.iter().try_fold(0_u64, |total, block| {
        total
            .checked_add(block.raw_size)
            .ok_or_else(|| ArchiveError::Vz("VZ 规划块总大小溢出".into()))
    })?;
    if planned_total != plan.total_raw_size {
        return Err(ArchiveError::Vz("VZ 规划块总大小不一致".into()));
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
        .ok_or_else(|| ArchiveError::Vz("VZ 算法表位数溢出".into()))?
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
                return Err(ArchiveError::Vz("VZ 临时块复制不完整".into()));
            }
            data_length = data_length
                .checked_add(copied)
                .ok_or_else(|| ArchiveError::Vz("VZ 数据区长度溢出".into()))?;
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
                filter_delta: block.filter.delta,
                delta_distance: block.delta_distance,
                codec_prop: block.codec_prop,
            });
        }

        let index_offset = (HEADER_LEN as u64)
            .checked_add(data_length)
            .ok_or_else(|| ArchiveError::Vz("VZ 索引偏移溢出".into()))?;
        let index_bytes = encode_index(&options, &records, &plan.entries)?;
        if index_bytes.len() as u64 > MAX_INDEX_SIZE {
            return Err(ArchiveError::Vz("VZ 索引超过格式大小上限".into()));
        }
        file.write_all(&index_bytes)?;
        let header = build_archive_header(&options, data_length, index_offset, &index_bytes)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.flush()?;
    }
    temporary
        .persist(destination)
        .map_err(|error| ArchiveError::Io(error.error))?;

    Ok(CreatedVz {
        details: CreateDetails {
            entry_count: entries.len(),
            algorithm,
        },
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
        (parallel_limit / worker_count).max(1).min(candidate_count)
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
                        Err(ArchiveError::Vz("VZ 压缩工作线程异常终止".into())),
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
            return Err(ArchiveError::Vz("VZ 压缩块索引无效".into()));
        }
        collected[index] = Some(block);
    }
    collected
        .into_iter()
        .map(|block| block.ok_or_else(|| ArchiveError::Vz("VZ 压缩块缺失".into())))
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
        .map_err(|_| ArchiveError::Vz("VZ 压缩块大小超出平台限制".into()))?;
    let file_path = block_temp_path.join(format!("block-{:010}.bin", spec.index));
    std::fs::write(&file_path, &choice.bytes)?;
    Ok(CompressedBlockFile {
        index: spec.index,
        logical_offset: spec.logical_offset,
        raw_size: spec.raw_size,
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
    let state = SelectionState {
        best: Mutex::new(None),
        limit: Arc::new(AtomicUsize::new(raw_len.max(1))),
    };
    let mut last_error: Option<ArchiveError> = None;
    let mut any_non_error = false;

    for filter_flags in filters {
        let filtered = if filter_flags.is_none() {
            None
        } else {
            match filter::apply_filters(&raw, filter_flags, options.delta_distance) {
                Ok(data) => Some(data),
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            }
        };
        let input = filtered.as_deref().unwrap_or(&raw);
        let outcome = run_codec_round(
            input,
            filter_flags,
            &codecs,
            options,
            candidate_threads,
            intra_workers,
            &state,
        );
        any_non_error |= outcome.finished || outcome.cancelled;
        if let Some(error) = outcome.error {
            if filter_flags.is_none() && !auto_codec {
                return Err(error);
            }
            last_error = Some(error);
        }
    }

    let best = state
        .best
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(best) = best {
        return Ok(best);
    }
    if !any_non_error && let Some(error) = last_error {
        return Err(error);
    }

    let mut raw = raw;
    raw.shrink_to_fit();
    Ok(BlockChoice {
        codec: options.archive_codec,
        stored: true,
        filter: filter::FilterFlags::NONE,
        delta_distance: 0,
        codec_prop: 0,
        bytes: raw,
    })
}

struct SelectionState {
    best: Mutex<Option<BlockChoice>>,
    limit: Arc<AtomicUsize>,
}

#[derive(Default)]
struct RoundOutcome {
    finished: bool,
    cancelled: bool,
    error: Option<ArchiveError>,
}

fn run_codec_round(
    input: &[u8],
    filter_flags: filter::FilterFlags,
    codecs: &[ArchiveCodec],
    options: &VzOptions,
    candidate_threads: usize,
    intra_workers: usize,
    state: &SelectionState,
) -> RoundOutcome {
    let workers = candidate_threads.min(codecs.len()).max(1);
    let next_codec = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next_codec = &next_codec;
            handles.push(scope.spawn(move || -> RoundOutcome {
                let mut outcome = RoundOutcome::default();
                loop {
                    let index = next_codec.fetch_add(1, Ordering::Relaxed);
                    let Some(&codec) = codecs.get(index) else {
                        break;
                    };
                    match codec::encode_with_limit(
                        codec,
                        input,
                        options,
                        intra_workers,
                        Arc::clone(&state.limit),
                    ) {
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
                                    codec,
                                    stored: false,
                                    filter: filter_flags,
                                    delta_distance: if filter_flags.delta {
                                        options.delta_distance
                                    } else {
                                        0
                                    },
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
                    combined.error = Some(ArchiveError::Vz("VZ 自动选码工作线程异常终止".into()));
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

pub(super) fn read_archive(path: &Path) -> Result<ArchiveSummary> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let header = read_header(&mut file, file_len)?;
    let index = read_index(&mut file, &header, file_len)?;
    let mut entries: Vec<ArchiveEntry> = index
        .entries
        .iter()
        .map(|entry| ArchiveEntry {
            path: entry.path.clone(),
            size: entry.size,
            compressed_size: None,
            is_dir: entry.is_dir,
            encrypted: false,
        })
        .collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let file_count = entries.iter().filter(|entry| !entry.is_dir).count();
    let total_size = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .sum();
    Ok(ArchiveSummary {
        format: ArchiveFormat::Vz,
        file_name: display_file_name(path),
        archive_size: 0,
        entry_count: entries.len(),
        file_count,
        total_size,
        compressed_size: Some(header.data_length),
        entries,
    })
}

pub(super) fn extract_archive(path: &Path, destination: &Path) -> Result<()> {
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
            file_ranges.push(FileRange {
                entry_index,
                start: entry.data_offset,
                end: entry.data_offset + entry.size,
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
            .ok_or_else(|| ArchiveError::Vz("VZ 块结束偏移溢出".into()))?;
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
                    .map_err(|_| ArchiveError::Vz("VZ 解压数据偏移溢出".into()))?;
                let raw_end = usize::try_from(end - block_start)
                    .map_err(|_| ArchiveError::Vz("VZ 解压数据偏移溢出".into()))?;
                let file = opened_files
                    .get_mut(&range.entry_index)
                    .ok_or_else(|| ArchiveError::Vz("VZ 输出文件状态丢失".into()))?;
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
        return Err(ArchiveError::Vz("VZ 条目数据未能完整解压".into()));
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
            return Err(ArchiveError::Vz(format!(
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
        .map_err(|_| ArchiveError::Vz("VZ 索引超过平台可寻址大小".into()))?;
    if len > MAX_INDEX_SIZE as usize {
        return Err(ArchiveError::Vz("VZ 索引超过大小上限".into()));
    }
    file.seek(SeekFrom::Start(header.index_offset))?;
    let mut bytes = vec![0_u8; len];
    file.read_exact(&mut bytes)?;
    decode_index(&bytes, header, file_len)
}

fn decode_block(archive: &mut File, block: &BlockRecord, options: &VzOptions) -> Result<Vec<u8>> {
    if block.stored_size > block.raw_size || block.raw_size > MAX_BLOCK_RAW_SIZE {
        return Err(ArchiveError::Vz("VZ 块大小不满足安全上限".into()));
    }
    let stored_len = usize::try_from(block.stored_size)
        .map_err(|_| ArchiveError::Vz("VZ 存储块超过平台可寻址大小".into()))?;
    archive.seek(SeekFrom::Start(block.stored_offset))?;
    let mut stored = vec![0_u8; stored_len];
    archive.read_exact(&mut stored)?;
    if crc32fast::hash(&stored) != block.stored_crc32 {
        return Err(ArchiveError::Vz("VZ 块存储数据 CRC32 校验失败".into()));
    }

    let raw = if block.stored {
        stored
    } else {
        let filtered = codec::decode(
            block.codec,
            &stored,
            block.raw_size,
            options,
            block.codec_prop,
        )?;
        let flags = filter::FilterFlags {
            bcj2: block.filter_bcj2,
            delta: block.filter_delta,
        };
        filter::undo_filters(filtered, block.raw_size, flags, block.delta_distance)?
    };
    if crc32fast::hash(&raw) != block.raw_crc32 {
        return Err(ArchiveError::Vz("VZ 块原始数据 CRC32 校验失败".into()));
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
    let options = options.normalized();
    let entries = collect_inputs(inputs)?;
    let total_raw = planner::total_raw_size_from_inputs(&entries)?;
    let candidates = planner::candidate_block_sizes(&options, total_raw);
    let compared_candidates = candidates.len();
    let temp = tempfile::Builder::new()
        .prefix(".voidzip-vz-auto-")
        .tempdir()?;

    let evaluate =
        |size_mib: u64, eval_options: &VzOptions, tag: &str| -> Result<(u64, u64, usize, usize)> {
            let candidate_options = VzOptions {
                block_enabled: true,
                block_size_mib: size_mib,
                ..*eval_options
            }
            .normalized();
            let candidate_path = temp.path().join(format!("{tag}-{size_mib}.vz"));
            let created = create_entry_archive(&entries, &candidate_path, &candidate_options)?;
            let archive_size = candidate_path.metadata()?.len();
            std::fs::remove_file(&candidate_path)?;
            Ok((
                candidate_options.block_size_mib,
                archive_size,
                created.block_count,
                created.codec_table_bytes,
            ))
        };

    // Small candidate sets are verified directly. Larger searches first rank
    // every size with fast fixed-codec Zstandard archives (still carrying the
    // real 3-bit table and VZ index), then run the user's full preset on the
    // best finalist to confirm the exact size.
    let verify_sizes: Vec<u64> = if candidates.len() <= 1 {
        candidates
    } else {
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
        let mut screened = Vec::with_capacity(candidates.len());
        let next_screen = AtomicUsize::new(0);
        let (sender, receiver) = mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..proxy_parallel {
                let sender = sender.clone();
                let next_screen = &next_screen;
                let candidates = &candidates;
                let evaluate = &evaluate;
                let screen_options = &screen_options;
                scope.spawn(move || {
                    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        loop {
                            let index = next_screen.fetch_add(1, Ordering::Relaxed);
                            let Some(&size_mib) = candidates.get(index) else {
                                break;
                            };
                            let result = evaluate(size_mib, screen_options, "screen")
                                .map(|(size, archive_size, _, _)| (size, archive_size));
                            let failed = result.is_err();
                            let _ = sender.send(result);
                            if failed {
                                break;
                            }
                        }
                    }))
                    .is_err();
                    if panicked {
                        let _ = sender.send(Err(ArchiveError::Vz(
                            "VZ 自动块大小筛选线程异常终止".into(),
                        )));
                    }
                });
            }
        });
        drop(sender);
        for result in receiver {
            screened.push(result?);
        }
        screened.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)));
        screened
            .into_iter()
            .take(1)
            .map(|(size_mib, _)| size_mib)
            .collect()
    };

    let verified_candidates = verify_sizes.len();
    let mut verified = Vec::with_capacity(verified_candidates);
    for size_mib in verify_sizes {
        verified.push(evaluate(size_mib, &options, "verify")?);
    }
    let (block_size_mib, archive_size, block_count, codec_table_bytes) = verified
        .into_iter()
        .min_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)))
        .ok_or_else(|| ArchiveError::Vz("没有可用的 VZ 块大小候选".into()))?;

    Ok(VzBlockSizeRecommendation {
        block_size_mib,
        archive_size,
        block_count,
        codec_table_bytes,
        compared_candidates,
        verified_candidates,
    })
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
    use crate::archive::{create_archive, extract_archive, open_archive};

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
        create_archive(ArchiveFormat::Vz, std::slice::from_ref(&source), &archive).unwrap();

        let summary = open_archive(&archive).unwrap();
        assert_eq!(summary.format, ArchiveFormat::Vz);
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
        let summary = open_archive(&archive).unwrap();
        assert_eq!(summary.format, ArchiveFormat::Vz);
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
        create_archive(ArchiveFormat::Vz, std::slice::from_ref(&source), &archive).unwrap();
        let mut bytes = std::fs::read(&archive).unwrap();
        let file_len = bytes.len() as u64;
        let header = parse_archive_header(&bytes[..HEADER_LEN], file_len).unwrap();
        let index_start = header.index_offset as usize;
        let needle = b"safe.txt";
        let position = bytes[index_start..]
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap()
            + index_start;
        bytes[position..position + 5].copy_from_slice(b"../x!");

        let payload_crc = crc32fast::hash(&bytes[index_start + 20..]);
        bytes[index_start + 16..index_start + 20].copy_from_slice(&payload_crc.to_le_bytes());
        let index_crc = crc32fast::hash(&bytes[index_start..]);
        bytes[48..52].copy_from_slice(&index_crc.to_le_bytes());
        let header_crc = crc32fast::hash(&bytes[..52]);
        bytes[52..56].copy_from_slice(&header_crc.to_le_bytes());
        std::fs::write(&archive, bytes).unwrap();

        let output = temp.path().join("unsafe-output");
        let error = extract_archive(&archive, &output).unwrap_err();
        assert!(matches!(error, crate::archive::ArchiveError::UnsafePath(_)));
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
        assert!(recommendation.archive_size > 0);
        assert!(recommendation.block_count >= 1);
        assert!(recommendation.compared_candidates >= 2);
        assert!(recommendation.verified_candidates >= 1);
        assert!(recommendation.verified_candidates <= 1);
        assert!(recommendation.compared_candidates >= recommendation.verified_candidates);
        assert_eq!(
            recommendation.codec_table_bytes,
            (recommendation.block_count * 3).div_ceil(8)
        );
    }

    fn create_archive_with_options(
        inputs: &[PathBuf],
        destination: &Path,
        options: &VzOptions,
    ) -> Result<crate::archive::CreateReport> {
        let details = create_entry_archive(&collect_inputs(inputs)?, destination, options)?;
        Ok(crate::archive::CreateReport {
            entry_count: details.details.entry_count,
            algorithm: details.details.algorithm,
            archive_size: destination.metadata()?.len(),
        })
    }
}
