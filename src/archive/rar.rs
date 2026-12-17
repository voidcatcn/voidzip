//! RAR listing and extraction through the bundled `unrar` backend.
//!
//! RAR remains read-only because `unrar` does not implement archive creation.

use std::path::Path;

use unrar::Archive;

use super::{ArchiveEntry, ArchiveFormat, ArchiveSummary, Result};

pub(super) fn read_archive(path: &Path) -> Result<ArchiveSummary> {
    let mut entries = Vec::new();
    let mut total_size = 0_u64;
    let mut file_count = 0_usize;

    for header in Archive::new(path).as_first_part().open_for_listing()? {
        let header = header?;
        let is_dir = header.is_directory();
        if !is_dir {
            total_size = total_size.saturating_add(header.unpacked_size);
            file_count += 1;
        }
        entries.push(ArchiveEntry {
            path: header.filename.to_string_lossy().replace('\\', "/"),
            size: header.unpacked_size,
            compressed_size: None,
            is_dir,
            encrypted: header.is_encrypted(),
        });
    }

    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(ArchiveSummary {
        format: ArchiveFormat::Rar,
        file_name: display_file_name(path),
        archive_size: 0,
        entry_count: entries.len(),
        file_count,
        total_size,
        compressed_size: None,
        entries,
    })
}

pub(super) fn extract_archive(path: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    let archive = Archive::new(path).as_first_part().open_for_processing()?;
    let mut cursor = archive.read_header()?;

    while let Some(entry) = cursor {
        cursor = entry.extract_with_base(destination)?.read_header()?;
    }
    Ok(())
}

pub(super) fn verify_archive(path: &Path) -> Result<()> {
    let archive = Archive::new(path).as_first_part().open_for_processing()?;
    let mut cursor = archive.read_header()?;
    while let Some(entry) = cursor {
        cursor = entry.test()?.read_header()?;
    }
    Ok(())
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}
