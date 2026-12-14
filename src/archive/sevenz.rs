//! 7z backend built on `sevenz-rust2`.

use std::fs::File;
use std::path::{Path, PathBuf};

use sevenz_rust2::{ArchiveEntry as SevenZEntry, ArchiveReader, ArchiveWriter, Password};

use super::{ArchiveEntry, ArchiveFormat, ArchiveSummary, Result, collect_inputs};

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

pub(super) fn create_archive(inputs: &[PathBuf], destination: &Path) -> Result<usize> {
    let entries = collect_inputs(inputs)?;
    let mut writer = ArchiveWriter::create(destination)?;
    writer.set_encrypt_header(false);

    let mut count = 0_usize;
    for entry in entries {
        let archive_entry = SevenZEntry::from_path(&entry.source, entry.name);
        if archive_entry.is_directory {
            writer.push_archive_entry(archive_entry, None::<File>)?;
        } else {
            let source = File::open(&entry.source)?;
            writer.push_archive_entry(archive_entry, Some(source))?;
        }
        count += 1;
    }
    writer.finish()?;
    Ok(count)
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
