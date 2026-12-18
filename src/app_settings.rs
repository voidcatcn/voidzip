//! Per-user VZ settings persistence.

use std::path::Path;

use voidzip::archive::VzOptions;
use voidzip::i18n::Language;

#[cfg(not(test))]
const SETTINGS_FILE: &str = "settings.json";
#[cfg(not(test))]
const LANGUAGE_FILE: &str = "language.json";

pub fn load_language() -> Language {
    #[cfg(test)]
    {
        Language::ZhCn
    }
    #[cfg(not(test))]
    {
        if let Some(language) = std::env::var("VOIDZIP_LANG")
            .ok()
            .as_deref()
            .and_then(Language::from_tag)
        {
            return language;
        }
        language_path()
            .and_then(|path| load_language_from_path(&path))
            .unwrap_or_else(Language::detect_system)
    }
}

pub fn save_language(language: Language) -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = language;
        Ok(())
    }
    #[cfg(not(test))]
    {
        let path = language_path().ok_or_else(|| "无法确定用户配置目录".to_owned())?;
        save_language_to_path(&path, language)
    }
}

pub fn load_vz_options() -> VzOptions {
    #[cfg(test)]
    {
        VzOptions::default()
    }
    #[cfg(not(test))]
    {
        settings_path().map_or_else(VzOptions::default, |path| load_from_path(&path))
    }
}

pub fn save_vz_options(options: &VzOptions) -> Result<(), String> {
    #[cfg(test)]
    {
        let _ = options;
        Ok(())
    }
    #[cfg(not(test))]
    {
        let path = settings_path().ok_or_else(|| "无法确定用户配置目录".to_owned())?;
        save_to_path(&path, options)
    }
}

fn load_from_path(path: &Path) -> VzOptions {
    let bytes = std::fs::read(path).unwrap_or_default();
    serde_json::from_slice::<VzOptions>(&bytes)
        .unwrap_or_default()
        .normalized()
}

fn load_language_from_path(path: &Path) -> Option<Language> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_language_to_path(path: &Path, language: Language) -> Result<(), String> {
    let bytes =
        serde_json::to_vec(&language).map_err(|error| format!("无法序列化语言配置：{error}"))?;
    write_atomic(path, &bytes, "语言配置")
}

fn save_to_path(path: &Path, options: &VzOptions) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(&options.normalized())
        .map_err(|error| format!("无法序列化 VZ 配置：{error}"))?;
    write_atomic(path, &bytes, "VZ 配置")
}

fn write_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "无法确定用户配置目录".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|error| format!("无法创建配置目录：{error}"))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".voidzip-settings-")
        .tempfile_in(parent)
        .map_err(|error| format!("无法创建临时配置：{error}"))?;
    use std::io::Write;
    temporary
        .write_all(bytes)
        .map_err(|error| format!("无法写入{label}：{error}"))?;
    temporary
        .flush()
        .map_err(|error| format!("无法保存{label}：{error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("无法同步{label}：{error}"))?;
    temporary
        .persist(path)
        .map_err(|error| format!("无法保存{label}：{}", error.error))?;
    Ok(())
}

#[cfg(not(test))]
fn settings_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(PathBuf::from)
            .map(|base| base.join("VoidZip"))
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(PathBuf::from).map(|home| {
            home.join("Library")
                .join("Application Support")
                .join("VoidZip")
        })
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|base| base.join("voidzip"))
    }
}

#[cfg(not(test))]
fn settings_path() -> Option<std::path::PathBuf> {
    settings_dir().map(|directory| directory.join(SETTINGS_FILE))
}

#[cfg(not(test))]
fn language_path() -> Option<std::path::PathBuf> {
    settings_dir().map(|directory| directory.join(LANGUAGE_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_uses_json() {
        let options = VzOptions {
            archive_codec: voidzip::archive::ArchiveCodec::Lzma2,
            block_size_mib: 16,
            ..VzOptions::default()
        }
        .normalized();
        let json = serde_json::to_vec(&options).unwrap();
        let decoded: VzOptions = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded, options);
    }

    #[test]
    fn settings_file_atomically_round_trips_in_a_temp_directory() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("VoidZip").join("settings.json");
        let options = VzOptions {
            archive_codec: voidzip::archive::ArchiveCodec::Brotli,
            block_enabled: false,
            block_size_mib: 8,
            solid_data_size_mib: 32,
            lzma_lc: 2,
            lzma_lp: 1,
            delta_distance: 16,
            ..VzOptions::default()
        }
        .normalized();

        save_to_path(&path, &options).unwrap();
        assert_eq!(load_from_path(&path), options);

        let replacement = VzOptions {
            archive_codec: voidzip::archive::ArchiveCodec::Zstd,
            block_size_mib: 2,
            ..VzOptions::default()
        }
        .normalized();
        save_to_path(&path, &replacement).unwrap();
        assert_eq!(load_from_path(&path), replacement);
    }

    #[test]
    fn language_setting_atomically_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("VoidZip").join("language.json");
        for language in Language::ALL {
            save_language_to_path(&path, language).unwrap();
            assert_eq!(load_language_from_path(&path), Some(language));
        }
        std::fs::write(&path, b"\"invalid\"").unwrap();
        assert_eq!(load_language_from_path(&path), None);
    }

    #[test]
    fn public_save_is_isolated_from_the_real_user_profile_in_tests() {
        let options = VzOptions {
            block_size_mib: 8,
            ..VzOptions::default()
        };
        assert!(save_vz_options(&options).is_ok());
    }
}
