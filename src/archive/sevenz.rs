//! 7z backend built on `sevenz-rust2`.

use std::fs::File;
use std::path::{Path, PathBuf};

use sevenz_rust2::encoder_options::{Bzip2Options, Lzma2Options, LzmaOptions, PpmdOptions};
use sevenz_rust2::{
    ArchiveEntry as SevenZEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod,
    Password,
};

use super::{
    ArchiveEntry, ArchiveError, ArchiveFormat, ArchiveSummary, CompressionPolicy, CreateDetails,
    InputEntry, Result, collect_inputs,
};

pub(super) fn read_archive(path: &Path) -> Result<ArchiveSummary> {
    let reader = ArchiveReader::open(path, Password::empty())?;
    let mut entries: Vec<ArchiveEntry> = reader
        .archive()
        .files
        .iter()
        .enumerate()
        .map(|(index, entry)| ArchiveEntry {
            path: entry.name.clone(),
            size: entry.size,
            compressed_size: entry.has_stream.then_some(entry.compressed_size),
            is_dir: entry.is_directory,
            encrypted: entry.has_stream && reader.archive().is_file_encrypted(index),
        })
        .collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));

    let file_count = entries.iter().filter(|entry| !entry.is_dir).count();
    let total_size = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.size)
        .sum();
    let compressed_size = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.compressed_size.unwrap_or(0))
        .sum();

    Ok(ArchiveSummary {
        format: ArchiveFormat::SevenZ,
        file_name: display_file_name(path),
        archive_size: 0,
        entry_count: entries.len(),
        file_count,
        total_size,
        compressed_size: Some(compressed_size),
        entries,
    })
}

fn auto_candidates() -> Vec<(&'static str, Vec<EncoderConfiguration>)> {
    vec![
        ("LZMA2", vec![Lzma2Options::from_level(9).into()]),
        ("LZMA", vec![LzmaOptions::from_level(9).into()]),
        ("PPMd", vec![PpmdOptions::from_level(9).into()]),
        ("BZip2", vec![Bzip2Options::from_level(9).into()]),
        ("Copy", vec![EncoderMethod::COPY.into()]),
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
            write_sevenz_archive(&entries, destination, None)?;
            Ok(CreateDetails {
                entry_count: entries.len(),
                algorithm: "LZMA2".into(),
            })
        }
        CompressionPolicy::AutoBest => create_best_archive(&entries, destination),
    }
}

fn create_best_archive(entries: &[InputEntry], destination: &Path) -> Result<CreateDetails> {
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let temp_dir = tempfile::Builder::new()
        .prefix(".voidzip-sevenz-")
        .tempdir_in(parent)?;
    let mut best: Option<(PathBuf, u64, &'static str)> = None;
    let mut last_error = None;

    for (index, (label, methods)) in auto_candidates().into_iter().enumerate() {
        let candidate_path = temp_dir.path().join(format!("candidate-{index}.7z"));
        match write_sevenz_archive(entries, &candidate_path, Some(methods)) {
            Ok(()) => {
                let size = candidate_path.metadata()?.len();
                if best
                    .as_ref()
                    .is_none_or(|(_, best_size, _)| size < *best_size)
                {
                    best = Some((candidate_path, size, label));
                }
            }
            Err(error) => last_error = Some(error),
        }
    }

    let (best_path, _, algorithm) = best.ok_or_else(|| {
        last_error.unwrap_or_else(|| ArchiveError::Message("没有可用的 7Z 压缩算法".into()))
    })?;
    std::fs::copy(best_path, destination)?;
    Ok(CreateDetails {
        entry_count: entries.len(),
        algorithm: algorithm.to_owned(),
    })
}

fn write_sevenz_archive(
    entries: &[InputEntry],
    destination: &Path,
    methods: Option<Vec<EncoderConfiguration>>,
) -> Result<()> {
    let mut writer = ArchiveWriter::create(destination)?;
    writer.set_encrypt_header(false);
    if let Some(methods) = methods {
        writer.set_content_methods(methods);
    }

    for entry in entries {
        let archive_entry = SevenZEntry::from_path(&entry.source, entry.name.clone());
        if archive_entry.is_directory {
            writer.push_archive_entry(archive_entry, None::<File>)?;
        } else {
            let source = File::open(&entry.source)?;
            writer.push_archive_entry(archive_entry, Some(source))?;
        }
    }
    writer.finish()?;
    Ok(())
}
pub(super) fn extract_archive(path: &Path, destination: &Path) -> Result<()> {
    sevenz_rust2::decompress_file(path, destination)?;
    Ok(())
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
