//! Per-user Explorer context-menu registration.
//!
//! The Win10 classic menu and the Win11 Explorer command path both use the
//! same `IExplorerCommand` CLSID. All writes stay under HKEY_CURRENT_USER.

use std::path::{Path, PathBuf};

use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

pub const MENU_CLSID: &str = "{6f8d48d7-6425-45f8-a50a-1b91f1bb8a91}";
const CLSID_KEY: &str = "Software\\Classes\\CLSID\\{6f8d48d7-6425-45f8-a50a-1b91f1bb8a91}";
const ALL_OBJECTS_KEY: &str = "Software\\Classes\\AllFilesystemObjects\\shell\\VoidZipCompress";
const APP_KEY: &str = "Software\\VoidZip\\Shell";
const MENU_TITLE: &str = "使用 VoidZip 压缩";
const SHELL_DLL_NAME: &str = "voidzip_shell.dll";

pub fn install_current_user() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| format!("无法确定 VoidZip 路径：{error}"))?;
    let dll = shell_dll_path(&exe)?;
    install_paths(&exe, &dll)
}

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

fn install_paths(exe: &Path, dll: &Path) -> Result<(), String> {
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

    Ok(())
}

const CLSID_KEY_RELATIVE: &str = "CLSID\\{6f8d48d7-6425-45f8-a50a-1b91f1bb8a91}";
const ALL_OBJECTS_KEY_RELATIVE: &str = "AllFilesystemObjects\\shell\\VoidZipCompress";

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

fn io_error(error: std::io::Error) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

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
