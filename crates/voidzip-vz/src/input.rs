//! Filesystem input collection and atomic temporary-file persistence.

use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;
use walkdir::WalkDir;

use crate::{Result, VzError};

#[derive(Debug)]
pub(crate) struct InputEntry {
    pub(crate) source: PathBuf,
    pub(crate) name: String,
    pub(crate) is_dir: bool,
}

pub(crate) fn collect_inputs(inputs: &[PathBuf]) -> Result<Vec<InputEntry>> {
    let mut entries = Vec::new();
    let mut used_roots = std::collections::HashSet::new();

    for input in inputs {
        let metadata = std::fs::symlink_metadata(input)?;
        if metadata.file_type().is_symlink() {
            return Err(VzError::SymlinkUnsupported(input.clone()));
        }

        let original_name = input
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| VzError::InvalidInput(format!("无效的项目名称：{}", input.display())))?;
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
            return Err(VzError::InvalidInput(format!(
                "不支持的文件类型：{}",
                input.display()
            )));
        }

        for item in WalkDir::new(input).follow_links(false).sort_by_file_name() {
            let item = item.map_err(|error| VzError::InvalidInput(error.to_string()))?;
            let file_type = item.file_type();
            if file_type.is_symlink() {
                return Err(VzError::SymlinkUnsupported(item.path().to_owned()));
            }

            let relative = item.path().strip_prefix(input).map_err(|_| {
                VzError::InvalidInput(format!("无法计算相对路径：{}", item.path().display()))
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

pub(crate) fn persist_temp_file(mut temporary: NamedTempFile, destination: &Path) -> Result<()> {
    use std::io::Write;

    temporary.as_file_mut().flush()?;
    temporary.as_file_mut().sync_all()?;
    temporary
        .persist(destination)
        .map_err(|error| VzError::Io(error.error))?;
    Ok(())
}
