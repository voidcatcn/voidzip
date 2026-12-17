//! 7z backend built on `sevenz-rust2`.

use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};

use sevenz_rust2::encoder_options::{Bzip2Options, Lzma2Options, LzmaOptions, PpmdOptions};
use sevenz_rust2::{
    ArchiveEntry as SevenZEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod,
    Password,
};

use super::{
    ArchiveEntry, ArchiveError, ArchiveFormat, ArchiveSummary, CompressionPolicy, CreateDetails,
    InputEntry, Result, collect_inputs, parallel, persist_temp_file,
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
        .fold(0_u64, u64::saturating_add);
    let compressed_size = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| entry.compressed_size.unwrap_or(0))
        .fold(0_u64, u64::saturating_add);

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
            create_standard_archive(&entries, destination)?;
            Ok(CreateDetails {
                entry_count: entries.len(),
                algorithm: "LZMA2".into(),
            })
        }
        CompressionPolicy::AutoBest => create_best_archive(&entries, destination),
    }
}

fn create_standard_archive(entries: &[InputEntry], destination: &Path) -> Result<()> {
    let parent = destination_parent(destination);
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".voidzip-sevenz-")
        .tempfile_in(parent)?;
    write_sevenz_archive(entries, temporary.as_file_mut(), None)?;
    persist_temp_file(temporary, destination)
}

fn create_best_archive(entries: &[InputEntry], destination: &Path) -> Result<CreateDetails> {
    let parent = destination_parent(destination);
    std::fs::create_dir_all(parent)?;
    let candidates = auto_candidates();
    let size_limit = parallel::SharedSizeLimit::new();
    let workers = parallel::available_workers(candidates.len()).min(2);
    let results = parallel::run_parallel_jobs(candidates.len(), workers, |index| {
        let candidate = &candidates[index];
        let mut temporary = tempfile::Builder::new()
            .prefix(".voidzip-sevenz-")
            .tempfile_in(parent)?;
        write_sevenz_archive(
            entries,
            size_limit.writer(temporary.as_file_mut()),
            Some(candidate.1.clone()),
        )?;
        let size = temporary.as_file().metadata()?.len();
        size_limit.update(size);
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
                    best = Some((temporary, size, candidate.0));
                }
            }
            Some(Err(error)) => last_error = Some(error),
            None => {
                last_error = Some(ArchiveError::Message(format!(
                    "7Z 候选算法 {} 未返回结果",
                    candidate.0
                )));
            }
        }
    }

    let (temporary, _, algorithm) = best.ok_or_else(|| {
        last_error.unwrap_or_else(|| ArchiveError::Message("没有可用的 7Z 压缩算法".into()))
    })?;
    persist_temp_file(temporary, destination)?;
    Ok(CreateDetails {
        entry_count: entries.len(),
        algorithm: algorithm.to_owned(),
    })
}

fn write_sevenz_archive<W: Write + Seek>(
    entries: &[InputEntry],
    output: W,
    methods: Option<Vec<EncoderConfiguration>>,
) -> Result<()> {
    let mut writer = ArchiveWriter::new(output)?;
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

pub(super) fn verify_archive(path: &Path) -> Result<()> {
    fn drain_entry(
        _entry: &SevenZEntry,
        input: &mut dyn io::Read,
    ) -> std::result::Result<bool, sevenz_rust2::Error> {
        io::copy(input, &mut io::sink())?;
        Ok(true)
    }

    ArchiveReader::open(path, Password::empty())?.for_each_entries(&mut drain_entry)?;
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
