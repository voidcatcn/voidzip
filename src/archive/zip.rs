//! ZIP backend built on the `zip` crate.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::{
    ArchiveEntry, ArchiveError, ArchiveFormat, ArchiveSummary, CompressionPolicy, CreateDetails,
    InputEntry, Result, collect_inputs, parallel, persist_temp_file,
};

pub(super) fn read_archive(path: &Path) -> Result<ArchiveSummary> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut entries = Vec::with_capacity(archive.len());
    let mut total_size = 0_u64;
    let mut compressed_size = 0_u64;
    let mut file_count = 0_usize;

    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name()?.into_owned();
        let is_dir = entry.is_dir();
        if !is_dir {
            total_size = total_size.saturating_add(entry.size());
            compressed_size = compressed_size.saturating_add(entry.compressed_size());
            file_count += 1;
        }
        entries.push(ArchiveEntry {
            path: name,
            size: entry.size(),
            compressed_size: (!is_dir).then(|| entry.compressed_size()),
            is_dir,
            encrypted: entry.encrypted(),
        });
    }

    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(ArchiveSummary {
        format: ArchiveFormat::Zip,
        file_name: display_file_name(path),
        archive_size: 0,
        entry_count: entries.len(),
        file_count,
        total_size,
        compressed_size: Some(compressed_size),
        entries,
    })
}

#[derive(Clone, Copy)]
struct ZipCandidate {
    label: &'static str,
    method: CompressionMethod,
    level: Option<i64>,
}

fn standard_candidate() -> ZipCandidate {
    ZipCandidate {
        label: "Deflate",
        method: CompressionMethod::Deflated,
        level: None,
    }
}

fn auto_candidates() -> [ZipCandidate; 6] {
    [
        ZipCandidate {
            label: "Deflate",
            method: CompressionMethod::Deflated,
            level: Some(9),
        },
        ZipCandidate {
            label: "BZip2",
            method: CompressionMethod::Bzip2,
            level: Some(9),
        },
        ZipCandidate {
            label: "XZ",
            method: CompressionMethod::Xz,
            level: Some(9),
        },
        ZipCandidate {
            label: "PPMd",
            method: CompressionMethod::Ppmd,
            level: Some(6),
        },
        ZipCandidate {
            label: "Zstandard",
            method: CompressionMethod::Zstd,
            level: Some(22),
        },
        ZipCandidate {
            label: "Stored",
            method: CompressionMethod::Stored,
            level: None,
        },
    ]
}

pub(super) fn create_archive(
    inputs: &[PathBuf],
    destination: &Path,
    policy: CompressionPolicy,
) -> Result<CreateDetails> {
    let entries = collect_inputs(inputs)?;
    match policy {
        CompressionPolicy::Standard => {
            let entry_count = create_standard_archive(&entries, destination)?;
            Ok(CreateDetails {
                entry_count,
                algorithm: "Deflate".into(),
            })
        }
        CompressionPolicy::AutoBest => create_best_archive(&entries, destination),
    }
}

fn create_standard_archive(entries: &[InputEntry], destination: &Path) -> Result<usize> {
    let parent = destination_parent(destination);
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".voidzip-zip-")
        .tempfile_in(parent)?;
    let entry_count = write_zip_archive(entries, temporary.as_file_mut(), standard_candidate())?;
    persist_temp_file(temporary, destination)?;
    Ok(entry_count)
}

fn create_best_archive(entries: &[InputEntry], destination: &Path) -> Result<CreateDetails> {
    let parent = destination_parent(destination);
    std::fs::create_dir_all(parent)?;
    let candidates = auto_candidates();
    let workers = parallel::available_workers(candidates.len()).min(4);
    let results = parallel::run_parallel_jobs(candidates.len(), workers, |index| {
        let candidate = candidates[index];
        let mut temporary = tempfile::Builder::new()
            .prefix(".voidzip-zip-")
            .tempfile_in(parent)?;
        write_zip_archive(entries, temporary.as_file_mut(), candidate)?;
        let size = temporary.as_file().metadata()?.len();
        Ok((temporary, size))
    });

    let mut best: Option<(tempfile::NamedTempFile, u64, &'static str)> = None;
    let mut last_error = None;
    for (candidate, result) in candidates.iter().zip(results) {
        match result {
            Some(Ok((temporary, size))) => {
                if best
                    .as_ref()
                    .is_none_or(|(_, best_size, _)| size < *best_size)
                {
                    best = Some((temporary, size, candidate.label));
                }
            }
            Some(Err(error)) => last_error = Some(error),
            None => {
                last_error = Some(ArchiveError::Message(format!(
                    "ZIP 候选算法 {} 未返回结果",
                    candidate.label
                )));
            }
        }
    }

    let (temporary, _, algorithm) = best.ok_or_else(|| {
        last_error.unwrap_or_else(|| ArchiveError::Message("没有可用的 ZIP 压缩算法".into()))
    })?;
    persist_temp_file(temporary, destination)?;
    Ok(CreateDetails {
        entry_count: entries.len(),
        algorithm: algorithm.to_owned(),
    })
}

fn write_zip_archive<W: Write + Seek>(
    entries: &[InputEntry],
    output: W,
    candidate: ZipCandidate,
) -> Result<usize> {
    let mut writer = ZipWriter::new(output);
    let options = SimpleFileOptions::default()
        .compression_method(candidate.method)
        .compression_level(candidate.level)
        .large_file(true);
    let directory_options =
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut buffer = [0_u8; 64 * 1024];

    for entry in entries {
        if entry.is_dir {
            let directory_name = if entry.name.ends_with('/') {
                entry.name.clone()
            } else {
                format!("{}/", entry.name)
            };
            writer.add_directory(directory_name, directory_options)?;
        } else {
            writer.start_file(entry.name.clone(), options)?;
            let mut source = File::open(&entry.source)?;
            loop {
                let read = source.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                writer.write_all(&buffer[..read])?;
            }
        }
    }
    writer.finish()?;
    Ok(entries.len())
}

pub(super) fn extract_archive(path: &Path, destination: &Path) -> Result<()> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;

    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let relative = entry.enclosed_name().ok_or_else(|| {
            ArchiveError::UnsafePath(entry.name().unwrap_or_default().into_owned())
        })?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.is_symlink() {
            return Err(ArchiveError::SymlinkUnsupported(relative));
        }

        let output = destination.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&output)?;
            continue;
        }

        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut output_file = File::create(output)?;
        io::copy(&mut entry, &mut output_file)?;
        output_file.flush()?;
    }

    Ok(())
}

pub(super) fn verify_archive(path: &Path) -> Result<()> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let relative = entry.enclosed_name().ok_or_else(|| {
            ArchiveError::UnsafePath(entry.name().unwrap_or_default().into_owned())
        })?;
        if entry.is_symlink() {
            return Err(ArchiveError::SymlinkUnsupported(relative));
        }
        if !entry.is_dir() {
            io::copy(&mut entry, &mut io::sink())?;
        }
    }
    Ok(())
}

fn destination_parent(destination: &Path) -> &Path {
    destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
