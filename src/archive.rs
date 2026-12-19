//! VoidZip's archive engine.
//!
//! The UI only depends on this module's small format-neutral API. VZ creation,
//! reading, extraction and verification are delegated to the official
//! [`voidzip_vz`] crate shared with the CLI, while other formats remain in
//! their own backend modules.

mod parallel;
mod rar;
mod sevenz;
mod zip;

pub use voidzip_vz::{
    ArchiveCodec, BLOCK_SIZE_PRESETS, BROTLI_LGWIN_PRESETS, DELTA_DISTANCE_PRESETS,
    DICTIONARY_SIZE_PRESETS, MEMORY_PRESETS, SOLID_SIZE_PRESETS, THREAD_PRESETS,
    VzBlockSizeRecommendation, VzOptions, VzSearchPreset, ZSTD_WINDOW_LOG_PRESETS,
};

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use thiserror::Error;
use walkdir::WalkDir;

pub const SUPPORTED_OPEN_EXTENSIONS: &[&str] = &["zip", "7z", "rar", "vz"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    SevenZ,
    Rar,
    Vz,
}

impl ArchiveFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZ => "7z",
            Self::Rar => "rar",
            Self::Vz => "vz",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::SevenZ => "7Z",
            Self::Rar => "RAR",
            Self::Vz => "VZ",
        }
    }

    pub const fn can_create(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZ | Self::Vz)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompressionPolicy {
    #[default]
    Standard,
    AutoBest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateReport {
    pub entry_count: usize,
    pub algorithm: String,
    pub archive_size: u64,
}

pub(super) struct CreateDetails {
    pub entry_count: usize,
    pub algorithm: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveEntry {
    pub path: String,
    pub size: u64,
    pub compressed_size: Option<u64>,
    pub is_dir: bool,
    pub encrypted: bool,
}

impl ArchiveEntry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub fn depth(&self) -> usize {
        self.path.bytes().filter(|b| *b == b'/').count()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveSummary {
    pub format: ArchiveFormat,
    pub file_name: String,
    pub archive_size: u64,
    pub entry_count: usize,
    pub file_count: usize,
    pub total_size: u64,
    pub compressed_size: Option<u64>,
    pub entries: Vec<ArchiveEntry>,
}

impl ArchiveSummary {
    pub fn compression_ratio(&self) -> Option<f64> {
        let packed = self.compressed_size?;
        if self.total_size == 0 {
            return Some(0.0);
        }
        Some(packed as f64 / self.total_size as f64)
    }
}

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("不支持的压缩格式：{0}")]
    UnsupportedFormat(String),
    #[error("无法识别压缩包：{0}")]
    Unrecognized(PathBuf),
    #[error("压缩包扩展名与文件内容不匹配或文件已损坏：{0}")]
    InvalidFormat(PathBuf),
    #[error("压缩包条目路径不安全：{0}")]
    UnsafePath(String),
    #[error("符号链接暂不支持：{0}")]
    SymlinkUnsupported(PathBuf),
    #[error("ZIP 操作失败：{0}")]
    Zip(#[from] ::zip::result::ZipError),
    #[error("7z 操作失败：{0}")]
    SevenZ(#[from] sevenz_rust2::Error),
    #[error("RAR 操作失败：{0}")]
    Rar(#[from] unrar::error::UnrarError),
    #[error("VZ 操作失败：{0}")]
    Vz(String),
    #[error("文件操作失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Message(String),
}

pub type Result<T> = std::result::Result<T, ArchiveError>;

impl From<voidzip_vz::VzError> for ArchiveError {
    fn from(error: voidzip_vz::VzError) -> Self {
        match error {
            voidzip_vz::VzError::Io(error) => Self::Io(error),
            voidzip_vz::VzError::UnsafePath(path) => Self::UnsafePath(path),
            voidzip_vz::VzError::SymlinkUnsupported(path) => Self::SymlinkUnsupported(path),
            voidzip_vz::VzError::InvalidInput(message) => Self::Message(message),
            voidzip_vz::VzError::Format(message) => Self::Vz(message),
        }
    }
}

/// Detects the archive format from its signature first, then falls back to its
/// extension for valid but empty archives.
pub fn detect_format(path: impl AsRef<Path>) -> Result<ArchiveFormat> {
    let path = path.as_ref();
    let mut signature = [0_u8; 8];
    let read = File::open(path)?.read(&mut signature)?;
    let bytes = &signature[..read];

    if bytes.starts_with(b"VOIDZIP\0") {
        return Ok(ArchiveFormat::Vz);
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return Ok(ArchiveFormat::Zip);
    }
    if bytes.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
        return Ok(ArchiveFormat::SevenZ);
    }
    if bytes.starts_with(b"Rar!\x1a\x07") {
        return Ok(ArchiveFormat::Rar);
    }

    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("zip") => Ok(ArchiveFormat::Zip),
        Some("7z") => Ok(ArchiveFormat::SevenZ),
        Some("rar") => Ok(ArchiveFormat::Rar),
        Some("vz") => Ok(ArchiveFormat::Vz),
        Some(extension) => Err(ArchiveError::UnsupportedFormat(extension.to_owned())),
        None => Err(ArchiveError::Unrecognized(path.to_owned())),
    }
}

pub fn is_supported_archive(path: impl AsRef<Path>) -> bool {
    detect_format(path).is_ok()
}

fn open_vz_archive(path: &Path) -> Result<ArchiveSummary> {
    let summary = voidzip_vz::read_archive(path)?;
    Ok(ArchiveSummary {
        format: ArchiveFormat::Vz,
        file_name: summary.file_name,
        archive_size: summary.archive_size,
        entry_count: summary.entry_count,
        file_count: summary.file_count,
        total_size: summary.total_size,
        compressed_size: Some(summary.compressed_data_size),
        entries: summary
            .entries
            .into_iter()
            .map(|entry| ArchiveEntry {
                path: entry.path,
                size: entry.size,
                compressed_size: None,
                is_dir: entry.is_dir,
                encrypted: false,
            })
            .collect(),
    })
}

pub fn open_archive(path: impl AsRef<Path>) -> Result<ArchiveSummary> {
    let path = path.as_ref();
    let format = detect_format(path)?;
    let mut summary = match format {
        ArchiveFormat::Zip => zip::read_archive(path)?,
        ArchiveFormat::SevenZ => sevenz::read_archive(path)?,
        ArchiveFormat::Rar => rar::read_archive(path)?,
        ArchiveFormat::Vz => open_vz_archive(path)?,
    };
    summary.archive_size = path.metadata()?.len();
    Ok(summary)
}

fn create_vz_details(
    inputs: &[PathBuf],
    destination: &Path,
    options: &VzOptions,
) -> Result<CreateDetails> {
    let report = voidzip_vz::create_archive(inputs, destination, options)?;
    Ok(CreateDetails {
        entry_count: report.entry_count,
        algorithm: report.algorithm,
    })
}

pub fn create_archive(
    format: ArchiveFormat,
    inputs: &[PathBuf],
    destination: impl AsRef<Path>,
) -> Result<CreateReport> {
    create_archive_with_policy(format, inputs, destination, CompressionPolicy::Standard)
}

pub fn create_archive_with_policy(
    format: ArchiveFormat,
    inputs: &[PathBuf],
    destination: impl AsRef<Path>,
    policy: CompressionPolicy,
) -> Result<CreateReport> {
    if inputs.is_empty() {
        return Err(ArchiveError::Message("请至少选择一个文件或文件夹".into()));
    }
    let destination = destination.as_ref();
    let details = match format {
        ArchiveFormat::Zip => zip::create_archive(inputs, destination, policy)?,
        ArchiveFormat::SevenZ => sevenz::create_archive(inputs, destination, policy)?,
        ArchiveFormat::Vz => create_vz_details(inputs, destination, &VzOptions::default())?,
        ArchiveFormat::Rar => {
            return Err(ArchiveError::Message(
                "unrar 仅支持读取和解压，当前不能创建 RAR".into(),
            ));
        }
    };
    Ok(CreateReport {
        entry_count: details.entry_count,
        algorithm: details.algorithm,
        archive_size: destination.metadata()?.len(),
    })
}

pub fn create_vz_archive(
    inputs: &[PathBuf],
    destination: impl AsRef<Path>,
    options: &VzOptions,
) -> Result<CreateReport> {
    if inputs.is_empty() {
        return Err(ArchiveError::Message("请至少选择一个文件或文件夹".into()));
    }
    let report = voidzip_vz::create_archive(inputs, destination, options)?;
    Ok(CreateReport {
        entry_count: report.entry_count,
        algorithm: report.algorithm,
        archive_size: report.archive_size,
    })
}

pub fn recommend_vz_block_size(
    inputs: &[PathBuf],
    options: &VzOptions,
) -> Result<VzBlockSizeRecommendation> {
    if inputs.is_empty() {
        return Err(ArchiveError::Message("请先添加要压缩的文件或文件夹".into()));
    }
    voidzip_vz::recommend_block_size(inputs, options).map_err(Into::into)
}

/// Copy a completed file over `destination` using a same-directory temporary
/// file and atomic replace, so failed writes never destroy an existing archive.
pub fn copy_file_atomically(source: impl AsRef<Path>, destination: impl AsRef<Path>) -> Result<()> {
    let source = source.as_ref();
    let destination = destination.as_ref();
    let mut input = File::open(source)?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".voidzip-output-")
        .tempfile_in(parent)?;
    std::io::copy(&mut input, temporary.as_file_mut())?;
    persist_temp_file(temporary, destination)
}

/// Flush, sync and atomically replace `destination` with a completed temporary
/// archive. The temporary file lives in the destination directory so the
/// final replace stays on the same filesystem.
pub(super) fn persist_temp_file(
    mut temporary: tempfile::NamedTempFile,
    destination: &Path,
) -> Result<()> {
    temporary.as_file_mut().flush()?;
    temporary.as_file_mut().sync_all()?;
    temporary
        .persist(destination)
        .map_err(|error| ArchiveError::Io(error.error))?;
    Ok(())
}

pub fn extract_archive(path: impl AsRef<Path>, destination: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    let destination = destination.as_ref();
    std::fs::create_dir_all(destination)?;
    match detect_format(path)? {
        ArchiveFormat::Zip => zip::extract_archive(path, destination),
        ArchiveFormat::SevenZ => sevenz::extract_archive(path, destination),
        ArchiveFormat::Rar => rar::extract_archive(path, destination),
        ArchiveFormat::Vz => voidzip_vz::extract_archive(path, destination).map_err(Into::into),
    }
}

/// Verify every compressed stream and checksum without writing extracted
/// files to disk. This is the engine behind the CLI `test` command.
pub fn test_archive(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    match detect_format(path)? {
        ArchiveFormat::Zip => zip::verify_archive(path),
        ArchiveFormat::SevenZ => sevenz::verify_archive(path),
        ArchiveFormat::Rar => rar::verify_archive(path),
        ArchiveFormat::Vz => voidzip_vz::verify_archive(path).map_err(Into::into),
    }
}

#[derive(Debug)]
struct InputEntry {
    source: PathBuf,
    name: String,
    is_dir: bool,
}

fn collect_inputs(inputs: &[PathBuf]) -> Result<Vec<InputEntry>> {
    let mut entries = Vec::new();
    let mut used_roots = std::collections::HashSet::new();

    for input in inputs {
        let metadata = std::fs::symlink_metadata(input)?;
        if metadata.file_type().is_symlink() {
            return Err(ArchiveError::SymlinkUnsupported(input.clone()));
        }

        let original_name = input
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| ArchiveError::Message(format!("无效的项目名称：{}", input.display())))?;
        let root_name = unique_root_name(original_name, &mut used_roots);

        if metadata.is_file() {
            entries.push(InputEntry {
                source: input.clone(),
                name: normalize_archive_name(&root_name),
                is_dir: false,
            });
            continue;
        }

        if !metadata.is_dir() {
            return Err(ArchiveError::Message(format!(
                "不支持的文件类型：{}",
                input.display()
            )));
        }

        for item in WalkDir::new(input).follow_links(false).sort_by_file_name() {
            let item = item.map_err(|error| ArchiveError::Message(error.to_string()))?;
            let file_type = item.file_type();
            if file_type.is_symlink() {
                return Err(ArchiveError::SymlinkUnsupported(item.path().to_owned()));
            }

            let relative = item.path().strip_prefix(input).map_err(|_| {
                ArchiveError::Message(format!("无法计算相对路径：{}", item.path().display()))
            })?;
            let name = if relative.as_os_str().is_empty() {
                root_name.clone()
            } else {
                format!(
                    "{root_name}/{}",
                    relative
                        .components()
                        .map(|component| component.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/")
                )
            };

            entries.push(InputEntry {
                source: item.path().to_owned(),
                name: normalize_archive_name(&name),
                is_dir: file_type.is_dir(),
            });
        }
    }

    Ok(entries)
}

fn unique_root_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    if used.insert(name.to_owned()) {
        return name.to_owned();
    }

    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(name);
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 2.. {
        let candidate = match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("an unused duplicate name always exists")
}

fn normalize_archive_name(name: &str) -> String {
    name.replace('\\', "/").trim_matches('/').to_owned()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use ::zip::write::SimpleFileOptions;
    use tempfile::tempdir;

    use super::*;

    fn write_fixture(root: &Path) {
        std::fs::write(root.join("hello.txt"), b"hello from VoidZip").unwrap();
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/data.bin"), vec![7_u8; 4096]).unwrap();
    }

    #[test]
    fn zip_create_list_and_extract_round_trip() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        write_fixture(&source);

        let archive = temp.path().join("result.zip");
        create_archive(ArchiveFormat::Zip, std::slice::from_ref(&source), &archive).unwrap();
        test_archive(&archive).unwrap();
        let summary = open_archive(&archive).unwrap();
        assert_eq!(summary.format, ArchiveFormat::Zip);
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
                .any(|entry| entry.path == "source/nested/data.bin")
        );

        let output = temp.path().join("zip-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(
            std::fs::read(output.join("source/hello.txt")).unwrap(),
            b"hello from VoidZip"
        );
    }

    #[test]
    fn sevenz_create_list_and_extract_round_trip() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        write_fixture(&source);

        let archive = temp.path().join("result.7z");
        create_archive(
            ArchiveFormat::SevenZ,
            std::slice::from_ref(&source),
            &archive,
        )
        .unwrap();
        test_archive(&archive).unwrap();
        let summary = open_archive(&archive).unwrap();
        assert_eq!(summary.format, ArchiveFormat::SevenZ);
        assert!(
            summary
                .entries
                .iter()
                .any(|entry| entry.path == "source/hello.txt")
        );

        let output = temp.path().join("sevenz-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(
            std::fs::read(output.join("source/hello.txt")).unwrap(),
            b"hello from VoidZip"
        );
    }

    #[test]
    fn duplicate_selected_names_are_made_unique() {
        let temp = tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("same.txt"), b"first").unwrap();
        std::fs::write(second.join("same.txt"), b"second").unwrap();

        let archive = temp.path().join("duplicates.zip");
        create_archive(
            ArchiveFormat::Zip,
            &[first.join("same.txt"), second.join("same.txt")],
            &archive,
        )
        .unwrap();

        let summary = open_archive(&archive).unwrap();
        let names: Vec<_> = summary
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert!(names.contains(&"same.txt"));
        assert!(names.contains(&"same (2).txt"));
    }

    #[test]
    fn zip_path_traversal_is_rejected() {
        let temp = tempdir().unwrap();
        let archive_path = temp.path().join("unsafe.zip");
        let file = File::create(&archive_path).unwrap();
        let mut writer = ::zip::ZipWriter::new(file);
        writer
            .start_file("../escaped.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"escape").unwrap();
        writer.finish().unwrap();

        let output = temp.path().join("output");
        let error = extract_archive(&archive_path, &output).unwrap_err();
        assert!(matches!(error, ArchiveError::UnsafePath(_)));
        let test_error = test_archive(&archive_path).unwrap_err();
        assert!(matches!(test_error, ArchiveError::UnsafePath(_)));
        assert!(!temp.path().join("escaped.txt").exists());
    }

    #[test]
    fn optional_auto_policy_never_creates_a_larger_zip() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("compressible.txt");
        std::fs::write(&source, b"voidzip automatic compression ".repeat(4096)).unwrap();

        let standard_path = temp.path().join("standard.zip");
        let auto_path = temp.path().join("auto.zip");
        let standard = create_archive(
            ArchiveFormat::Zip,
            std::slice::from_ref(&source),
            &standard_path,
        )
        .unwrap();
        let automatic = create_archive_with_policy(
            ArchiveFormat::Zip,
            std::slice::from_ref(&source),
            &auto_path,
            CompressionPolicy::AutoBest,
        )
        .unwrap();

        assert_eq!(standard.algorithm, "Deflate");
        assert!(automatic.archive_size <= standard.archive_size);
        assert!(!automatic.algorithm.is_empty());
        assert!(open_archive(&auto_path).is_ok());
    }

    #[test]
    fn optional_auto_policy_never_creates_a_larger_sevenz() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("compressible.txt");
        std::fs::write(&source, b"voidzip automatic compression ".repeat(4096)).unwrap();

        let standard_path = temp.path().join("standard.7z");
        let auto_path = temp.path().join("auto.7z");
        let standard = create_archive(
            ArchiveFormat::SevenZ,
            std::slice::from_ref(&source),
            &standard_path,
        )
        .unwrap();
        let automatic = create_archive_with_policy(
            ArchiveFormat::SevenZ,
            std::slice::from_ref(&source),
            &auto_path,
            CompressionPolicy::AutoBest,
        )
        .unwrap();

        assert_eq!(standard.algorithm, "LZMA2");
        assert!(automatic.archive_size <= standard.archive_size);
        assert!(!automatic.algorithm.is_empty());
        assert!(open_archive(&auto_path).is_ok());
    }

    #[test]
    fn vz_create_with_options_lists_and_extracts_round_trip() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("hello.txt"), b"hello from VZ").unwrap();
        std::fs::write(source.join("nested/data.bin"), vec![9_u8; 4096]).unwrap();

        let archive = temp.path().join("custom.vz");
        let options = VzOptions {
            block_enabled: false,
            archive_codec: ArchiveCodec::Lzma2,
            dictionary_size_mib: 1,
            solid_data_size_mib: 1,
            compression_level: 3,
            ..VzOptions::default()
        };
        let report = create_vz_archive(std::slice::from_ref(&source), &archive, &options).unwrap();
        test_archive(&archive).unwrap();
        assert!(report.algorithm.contains("VZ"));
        assert_eq!(detect_format(&archive).unwrap(), ArchiveFormat::Vz);

        let summary = open_archive(&archive).unwrap();
        assert_eq!(summary.format, ArchiveFormat::Vz);
        assert!(
            summary
                .entries
                .iter()
                .any(|entry| entry.path == "source/hello.txt")
        );

        let output = temp.path().join("vz-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(
            std::fs::read(output.join("source/hello.txt")).unwrap(),
            b"hello from VZ"
        );
        assert_eq!(
            std::fs::read(output.join("source/nested/data.bin")).unwrap(),
            vec![9_u8; 4096]
        );
    }
    #[test]
    fn rar_fixture_lists_and_extracts() {
        let archive = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/version.rar");
        test_archive(&archive).unwrap();
        let summary = open_archive(&archive).unwrap();
        assert_eq!(summary.format, ArchiveFormat::Rar);
        assert_eq!(summary.file_count, 1);
        assert!(summary.entries.iter().any(|entry| entry.path == "VERSION"));

        let temp = tempdir().unwrap();
        let output = temp.path().join("rar-output");
        extract_archive(&archive, &output).unwrap();
        assert_eq!(
            std::fs::read_to_string(output.join("VERSION")).unwrap(),
            "unrar-0.4.0"
        );
    }

    #[test]
    fn failed_creation_preserves_the_existing_archive_and_avoids_side_effects() {
        let temp = tempdir().unwrap();
        let missing = temp.path().join("missing.txt");
        let existing = temp.path().join("existing.zip");
        std::fs::write(&existing, b"previous archive bytes").unwrap();

        for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
            assert!(create_archive(format, std::slice::from_ref(&missing), &existing).is_err());
            assert_eq!(std::fs::read(&existing).unwrap(), b"previous archive bytes");
        }
        assert!(
            create_vz_archive(
                std::slice::from_ref(&missing),
                &existing,
                &VzOptions::default()
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&existing).unwrap(), b"previous archive bytes");

        let nested = temp.path().join("new/nested/output.zip");
        assert!(create_archive(ArchiveFormat::Zip, &[missing], &nested).is_err());
        assert!(!nested.parent().unwrap().exists());
    }

    #[test]
    fn archive_creation_atomically_replaces_existing_targets() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("payload.txt");
        std::fs::write(&source, b"atomic replacement payload".repeat(128)).unwrap();
        let archive = temp.path().join("replacement.zip");
        std::fs::write(&archive, b"stale bytes").unwrap();

        create_archive(ArchiveFormat::Zip, &[source], &archive).unwrap();
        assert!(open_archive(&archive).is_ok());
        assert!(
            std::fs::read_dir(temp.path())
                .unwrap()
                .filter_map(std::result::Result::ok)
                .all(|entry| !entry.file_name().to_string_lossy().starts_with(".voidzip-"))
        );
    }

    #[test]
    fn atomic_copy_replaces_destination_and_cleans_its_temporary_file() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("source.bin");
        let destination = temp.path().join("destination.bin");
        std::fs::write(&source, b"new bytes").unwrap();
        std::fs::write(&destination, b"old bytes").unwrap();

        copy_file_atomically(&source, &destination).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"new bytes");
        assert!(
            std::fs::read_dir(temp.path())
                .unwrap()
                .filter_map(std::result::Result::ok)
                .all(|entry| !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".voidzip-output-"))
        );
    }

    #[test]
    fn vz_library_version_matches_application() {
        assert_eq!(voidzip_vz::CRATE_VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn format_detection_prefers_signature_over_extension() {
        let temp = tempdir().unwrap();
        let source = temp.path().join("payload.txt");
        std::fs::write(&source, b"not really a zip").unwrap();
        let archive = temp.path().join("payload.zip");
        create_archive(ArchiveFormat::Zip, &[source], &archive).unwrap();
        assert_eq!(detect_format(&archive).unwrap(), ArchiveFormat::Zip);
    }
}
