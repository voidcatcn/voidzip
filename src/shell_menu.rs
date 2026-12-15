//! Per-user Explorer context-menu configuration and registration.
//!
//! The Win10 classic menu and the Win11 Explorer command path both use the
//! same `IExplorerCommand` CLSID. All writes stay under HKEY_CURRENT_USER.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShellMenuConfig {
    pub enabled: bool,
    pub open_interface: bool,
    pub compress_zip: bool,
    pub compress_7z: bool,
    pub compress_minimum: bool,
}

impl Default for ShellMenuConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            open_interface: true,
            compress_zip: true,
            compress_7z: true,
            compress_minimum: true,
        }
    }
}

pub const fn supported() -> bool {
    cfg!(windows)
}

impl ShellMenuConfig {
    pub const fn command_count(self) -> usize {
        self.open_interface as usize
            + self.compress_zip as usize
            + self.compress_7z as usize
            + self.compress_minimum as usize
    }

    pub const fn has_commands(self) -> bool {
        self.command_count() > 0
    }
}

#[cfg(windows)]
use winreg::RegKey;
#[cfg(windows)]
use winreg::enums::HKEY_CURRENT_USER;

#[cfg(windows)]
pub const MENU_CLSID: &str = "{6f8d48d7-6425-45f8-a50a-1b91f1bb8a91}";
#[cfg(windows)]
const CLSID_KEY: &str = "Software\\Classes\\CLSID\\{6f8d48d7-6425-45f8-a50a-1b91f1bb8a91}";
#[cfg(windows)]
const ALL_OBJECTS_KEY: &str = "Software\\Classes\\AllFilesystemObjects\\shell\\VoidZipCompress";
#[cfg(windows)]
const APP_KEY: &str = "Software\\VoidZip\\Shell";
#[cfg(windows)]
const CONFIG_KEY: &str = "Software\\VoidZip\\Config";
#[cfg(windows)]
const MENU_TITLE: &str = "VoidZip";
#[cfg(windows)]
const SHELL_DLL_NAME: &str = "voidzip_shell.dll";

#[cfg(all(windows, not(test)))]
pub fn load_current_user() -> ShellMenuConfig {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let enabled = hkcu.open_subkey(CLSID_KEY).is_ok();
    let key = hkcu.open_subkey(CONFIG_KEY).ok();
    let read = |name: &str| {
        key.as_ref()
            .and_then(|key| key.get_value::<u32, _>(name).ok())
            .map(|value| value != 0)
            .unwrap_or(true)
    };
    ShellMenuConfig {
        enabled,
        open_interface: read("ShowOpenInterface"),
        compress_zip: read("ShowCompressZip"),
        compress_7z: read("ShowCompress7z"),
        compress_minimum: read("ShowCompressMinimum"),
    }
}

#[cfg(any(not(windows), test))]
pub fn load_current_user() -> ShellMenuConfig {
    ShellMenuConfig::default()
}

#[cfg(windows)]
pub fn apply_current_user(config: ShellMenuConfig) -> Result<(), String> {
    if !config.enabled {
        return uninstall_current_user();
    }
    if !config.has_commands() {
        return Err("至少需要启用一个右键菜单命令".into());
    }
    let exe = std::env::current_exe().map_err(|error| format!("无法确定 VoidZip 路径：{error}"))?;
    let dll = shell_dll_path(&exe)?;
    install_paths(&exe, &dll, config)
}

#[cfg(not(windows))]
pub fn apply_current_user(_config: ShellMenuConfig) -> Result<(), String> {
    Err("当前系统不支持 Windows 资源管理器右键菜单".into())
}

#[cfg(windows)]
pub fn install_current_user() -> Result<(), String> {
    let mut config = load_current_user();
    config.enabled = true;
    if !config.has_commands() {
        config = ShellMenuConfig {
            enabled: true,
            ..ShellMenuConfig::default()
        };
    }
    apply_current_user(config)
}

#[cfg(windows)]
pub fn uninstall_current_user() -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for key in [ALL_OBJECTS_KEY, CLSID_KEY] {
        let _ = hkcu.delete_subkey_all(key);
    }
    if let Ok(apps) = hkcu.open_subkey("Software\\VoidZip") {
        let _ = apps.delete_subkey_all("Shell");
    }
    Ok(())
}

#[cfg(windows)]
pub fn application_directory() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| format!("无法确定 VoidZip 路径：{error}"))?;
    Ok(exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf())
}

#[cfg(not(windows))]
pub fn application_directory() -> Result<PathBuf, String> {
    Err("当前系统不支持 Windows 资源管理器右键菜单".into())
}

#[cfg(windows)]
fn shell_dll_path(exe: &Path) -> Result<PathBuf, String> {
    let dll = exe
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SHELL_DLL_NAME);
    if !dll.is_file() {
        return Err(format!(
            "缺少 {}。请先运行 cargo build --release --manifest-path windows/shell/Cargo.toml --target-dir target",
            dll.display()
        ));
    }
    Ok(dll)
}

#[cfg(windows)]
fn install_paths(exe: &Path, dll: &Path, config: ShellMenuConfig) -> Result<(), String> {
    if !exe.is_file() {
        return Err(format!("VoidZip 可执行文件不存在：{}", exe.display()));
    }
    if !dll.is_file() {
        return Err(format!("Shell 扩展 DLL 不存在：{}", dll.display()));
    }

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let classes = hkcu.create_subkey("Software\\Classes").map_err(io_error)?;
    let classes = classes.0;

    let (clsid, _) = classes
        .create_subkey(CLSID_KEY_RELATIVE)
        .map_err(io_error)?;
    clsid
        .set_value("", &"VoidZip Explorer Command")
        .map_err(io_error)?;
    let (inproc, _) = clsid.create_subkey("InprocServer32").map_err(io_error)?;
    inproc
        .set_value("", &dll.to_string_lossy().as_ref())
        .map_err(io_error)?;
    inproc
        .set_value("ThreadingModel", &"Apartment")
        .map_err(io_error)?;

    register_verb(&classes, ALL_OBJECTS_KEY_RELATIVE, exe)?;

    let (app, _) = hkcu.create_subkey(APP_KEY).map_err(io_error)?;
    app.set_value("ExePath", &exe.to_string_lossy().as_ref())
        .map_err(io_error)?;
    app.set_value("DllPath", &dll.to_string_lossy().as_ref())
        .map_err(io_error)?;
    let (config_key, _) = hkcu.create_subkey(CONFIG_KEY).map_err(io_error)?;
    config_key
        .set_value("ShowOpenInterface", &(config.open_interface as u32))
        .map_err(io_error)?;
    config_key
        .set_value("ShowCompressZip", &(config.compress_zip as u32))
        .map_err(io_error)?;
    config_key
        .set_value("ShowCompress7z", &(config.compress_7z as u32))
        .map_err(io_error)?;
    config_key
        .set_value("ShowCompressMinimum", &(config.compress_minimum as u32))
        .map_err(io_error)?;

    Ok(())
}

#[cfg(windows)]
const CLSID_KEY_RELATIVE: &str = "CLSID\\{6f8d48d7-6425-45f8-a50a-1b91f1bb8a91}";
#[cfg(windows)]
const ALL_OBJECTS_KEY_RELATIVE: &str = "AllFilesystemObjects\\shell\\VoidZipCompress";

#[cfg(windows)]
fn register_verb(classes: &RegKey, relative: &str, exe: &Path) -> Result<(), String> {
    let (verb, _) = classes.create_subkey(relative).map_err(io_error)?;
    verb.set_value("MUIVerb", &MENU_TITLE).map_err(io_error)?;
    verb.set_value("Icon", &format!("{},0", exe.display()))
        .map_err(io_error)?;
    verb.set_value("MultiSelectModel", &"Player")
        .map_err(io_error)?;
    verb.set_value("ExplorerCommandHandler", &MENU_CLSID)
        .map_err(io_error)?;
    let (command, _) = verb.create_subkey("command").map_err(io_error)?;
    command
        .set_value("DelegateExecute", &MENU_CLSID)
        .map_err(io_error)?;
    command.set_value("", &"").map_err(io_error)?;
    Ok(())
}

#[cfg(windows)]
fn io_error(error: std::io::Error) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration_keeps_all_commands_visible() {
        let config = ShellMenuConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.command_count(), 4);
        assert!(config.has_commands());
    }

    #[cfg(windows)]
    #[test]
    fn shell_dll_must_sit_next_to_the_application() {
        let temp = tempfile::tempdir().unwrap();
        let exe = temp.path().join("voidzip.exe");
        std::fs::write(&exe, b"").unwrap();
        assert!(shell_dll_path(&exe).is_err());

        let dll = temp.path().join(SHELL_DLL_NAME);
        std::fs::write(&dll, b"").unwrap();
        assert_eq!(shell_dll_path(&exe).unwrap(), dll);
    }
}
