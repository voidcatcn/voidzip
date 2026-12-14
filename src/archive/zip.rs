//! ZIP backend built on the `zip` crate.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use super::{ArchiveEntry, ArchiveError, ArchiveFormat, ArchiveSummary, Result, collect_inputs};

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

pub(super) fn create_archive(inputs: &[PathBuf], destination: &Path) -> Result<usize> {
    let entries = collect_inputs(inputs)?;
    let file = File::create(destination)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);

    let mut count = 0_usize;
    for entry in entries {
        if entry.is_dir {
            let directory_name = if entry.name.ends_with('/') {
                entry.name
            } else {
                format!("{}/", entry.name)
            };
            writer.add_directory(directory_name, options)?;
        } else {
            writer.start_file(entry.name, options)?;
            let mut source = File::open(&entry.source)?;
            io::copy(&mut source, &mut writer)?;
        }
        count += 1;
    }
    writer.finish()?;
    Ok(count)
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

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
