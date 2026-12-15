#![cfg(windows)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER, HINSTANCE,
    S_FALSE,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECS_ENABLED, IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl,
    IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PWSTR, Ref, implement};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

const CLSID_VOIDZIP_MENU: GUID = GUID::from_u128(0x6f8d48d7_6425_45f8_a50a_1b91f1bb8a91);
const APP_KEY: &str = "Software\\VoidZip\\Shell";

#[implement(IExplorerCommand)]
struct VoidZipMenu;

impl IExplorerCommand_Impl for VoidZipMenu_Impl {
    fn GetTitle(&self, _items: Ref<'_, IShellItemArray>) -> windows::core::Result<PWSTR> {
        unsafe { SHStrDupW(&windows::core::HSTRING::from("使用 VoidZip 压缩")) }
    }

    fn GetIcon(&self, _items: Ref<'_, IShellItemArray>) -> windows::core::Result<PWSTR> {
        let icon = application_path()
            .map(|path| format!("{},0", path.display()))
            .unwrap_or_default();
        unsafe { SHStrDupW(&windows::core::HSTRING::from(icon)) }
    }

    fn GetToolTip(&self, _items: Ref<'_, IShellItemArray>) -> windows::core::Result<PWSTR> {
        unsafe { SHStrDupW(&windows::core::HSTRING::from("在 VoidZip 中压缩所选内容")) }
    }

    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(CLSID_VOIDZIP_MENU)
    }

    fn GetState(
        &self,
        _items: Ref<'_, IShellItemArray>,
        _ok_to_be_slow: BOOL,
    ) -> windows::core::Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(
        &self,
        items: Ref<'_, IShellItemArray>,
        _bind_ctx: Ref<'_, IBindCtx>,
    ) -> windows::core::Result<()> {
        catch_unwind(AssertUnwindSafe(|| -> windows::core::Result<()> {
            let paths = collect_paths(items.ok()?)?;
            if paths.is_empty() {
                return Err(E_FAIL.into());
            }
            let exe = application_path().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let mut command = Command::new(exe);
            command.creation_flags(0x08000000);
            command.arg("--compress").args(paths);
            command
                .spawn()
                .map(|_| ())
                .map_err(|_| windows::core::Error::from(E_FAIL))
        }))
        .map_err(|_| windows::core::Error::from(E_FAIL))?
    }

    fn GetFlags(&self) -> windows::core::Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct MenuFactory;

impl IClassFactory_Impl for MenuFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppvobject = std::ptr::null_mut() };
        if !punkouter.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IUnknown = VoidZipMenu.into();
        unsafe { command.query(riid, ppvobject) }.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

fn collect_paths(items: &IShellItemArray) -> windows::core::Result<Vec<PathBuf>> {
    let count = unsafe { items.GetCount()? };
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        let item = unsafe { items.GetItemAt(index)? };
        let display_name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
        let path = unsafe { display_name.to_string() }.map(PathBuf::from);
        unsafe {
            CoTaskMemFree(Some(display_name.0 as *const c_void));
        }
        paths.push(path?);
    }
    Ok(paths)
}

fn application_path() -> Option<PathBuf> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(APP_KEY).ok()?;
    let value: String = key.get_value("ExePath").ok()?;
    let path = PathBuf::from(value);
    path.is_file().then_some(path)
}

#[unsafe(no_mangle)]
pub extern "system" fn DllMain(_instance: HINSTANCE, _reason: u32, _reserved: *mut c_void) -> BOOL {
    BOOL(1)
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[unsafe(no_mangle)]
pub extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    if unsafe { *rclsid } != CLSID_VOIDZIP_MENU {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = MenuFactory.into();
    unsafe { factory.query(riid, ppv) }
}
