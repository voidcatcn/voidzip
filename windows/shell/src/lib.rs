#![cfg(windows)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER, HINSTANCE,
    S_FALSE, S_OK,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::UI::Shell::{
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECS_ENABLED, IEnumExplorerCommand, IEnumExplorerCommand_Impl,
    IExplorerCommand, IExplorerCommand_Impl, IShellItemArray, SHStrDupW, SIGDN_FILESYSPATH,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, PWSTR, Ref, implement};
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

const CLSID_VOIDZIP_MENU: GUID = GUID::from_u128(0x6f8d48d7_6425_45f8_a50a_1b91f1bb8a91);
const APP_KEY: &str = "Software\\VoidZip\\Shell";
const CONFIG_KEY: &str = "Software\\VoidZip\\Config";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuAction {
    Root,
    OpenInterface,
    CompressZip,
    CompressSevenZ,
    CompressMinimum,
}

pub fn submenu_entries() -> [(&'static str, &'static str); 4] {
    MenuAction::SUBCOMMANDS.map(|action| {
        (
            action.title(),
            action
                .argument()
                .expect("subcommands always carry an argument"),
        )
    })
}

fn actions_for(enabled: [bool; 4]) -> Vec<MenuAction> {
    MenuAction::SUBCOMMANDS
        .into_iter()
        .zip(enabled)
        .filter_map(|(action, enabled)| enabled.then_some(action))
        .collect()
}

pub fn visible_submenu_entries(enabled: [bool; 4]) -> Vec<(&'static str, &'static str)> {
    actions_for(enabled)
        .into_iter()
        .map(|action| {
            (
                action.title(),
                action
                    .argument()
                    .expect("subcommands always carry an argument"),
            )
        })
        .collect()
}

impl MenuAction {
    const SUBCOMMANDS: [Self; 4] = [
        Self::OpenInterface,
        Self::CompressZip,
        Self::CompressSevenZ,
        Self::CompressMinimum,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Root => "VoidZip",
            Self::OpenInterface => "打开压缩界面",
            Self::CompressZip => "压缩为 ZIP",
            Self::CompressSevenZ => "压缩为 7Z",
            Self::CompressMinimum => "压缩为最小",
        }
    }

    fn tooltip(self) -> &'static str {
        match self {
            Self::Root => "VoidZip 压缩菜单",
            Self::OpenInterface => "打开 VoidZip 并预填所选内容",
            Self::CompressZip => "在当前位置创建 ZIP 压缩包",
            Self::CompressSevenZ => "在当前位置创建 7Z 压缩包",
            Self::CompressMinimum => "比较 ZIP、7Z 与 VZ，保留体积更小的压缩包",
        }
    }

    fn setting_name(self) -> Option<&'static str> {
        match self {
            Self::Root => None,
            Self::OpenInterface => Some("ShowOpenInterface"),
            Self::CompressZip => Some("ShowCompressZip"),
            Self::CompressSevenZ => Some("ShowCompress7z"),
            Self::CompressMinimum => Some("ShowCompressMinimum"),
        }
    }

    fn is_enabled(self) -> bool {
        let Some(name) = self.setting_name() else {
            return true;
        };
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        hkcu.open_subkey(CONFIG_KEY)
            .ok()
            .and_then(|key| key.get_value::<u32, _>(name).ok())
            .map(|value| value != 0)
            .unwrap_or(true)
    }

    fn argument(self) -> Option<&'static str> {
        match self {
            Self::Root => None,
            Self::OpenInterface => Some("--compress-ui"),
            Self::CompressZip => Some("--compress-zip"),
            Self::CompressSevenZ => Some("--compress-7z"),
            Self::CompressMinimum => Some("--compress-min"),
        }
    }

    fn clsid(self) -> GUID {
        let suffix = match self {
            Self::Root => 0u128,
            Self::OpenInterface => 2,
            Self::CompressZip => 3,
            Self::CompressSevenZ => 4,
            Self::CompressMinimum => 5,
        };
        GUID::from_u128(0x6f8d48d7_6425_45f8_a50a_1b91f1bb8a91 + suffix)
    }
}

#[implement(IExplorerCommand)]
struct VoidZipCommand {
    action: MenuAction,
}

impl IExplorerCommand_Impl for VoidZipCommand_Impl {
    fn GetTitle(&self, _items: Ref<'_, IShellItemArray>) -> windows::core::Result<PWSTR> {
        let title = self.action.title();
        unsafe { SHStrDupW(&windows::core::HSTRING::from(title)) }
    }

    fn GetIcon(&self, _items: Ref<'_, IShellItemArray>) -> windows::core::Result<PWSTR> {
        let icon = application_path()
            .map(|path| format!("{},0", path.display()))
            .unwrap_or_default();
        unsafe { SHStrDupW(&windows::core::HSTRING::from(icon)) }
    }

    fn GetToolTip(&self, _items: Ref<'_, IShellItemArray>) -> windows::core::Result<PWSTR> {
        let tooltip = self.action.tooltip();
        unsafe { SHStrDupW(&windows::core::HSTRING::from(tooltip)) }
    }

    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(self.action.clsid())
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
        let Some(argument) = self.action.argument() else {
            return Ok(());
        };
        catch_unwind(AssertUnwindSafe(|| -> windows::core::Result<()> {
            let paths = collect_paths(items.ok()?)?;
            if paths.is_empty() {
                return Err(E_FAIL.into());
            }
            let exe = application_path().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let mut command = Command::new(exe);
            command.creation_flags(CREATE_NO_WINDOW);
            command.arg(argument).args(paths);
            command
                .spawn()
                .map(|_| ())
                .map_err(|_| windows::core::Error::from(E_FAIL))
        }))
        .map_err(|_| windows::core::Error::from(E_FAIL))?
    }

    fn GetFlags(&self) -> windows::core::Result<u32> {
        if self.action == MenuAction::Root {
            Ok(ECF_HASSUBCOMMANDS.0 as u32)
        } else {
            Ok(ECF_DEFAULT.0 as u32)
        }
    }

    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        if self.action != MenuAction::Root {
            return Err(E_NOTIMPL.into());
        }
        Ok(CommandEnumerator::new().into())
    }
}

#[implement(IEnumExplorerCommand)]
struct CommandEnumerator {
    actions: Vec<MenuAction>,
    next: AtomicUsize,
}

impl CommandEnumerator {
    fn new() -> Self {
        let actions = actions_for(MenuAction::SUBCOMMANDS.map(MenuAction::is_enabled));
        Self {
            actions,
            next: AtomicUsize::new(0),
        }
    }
}

impl IEnumExplorerCommand_Impl for CommandEnumerator_Impl {
    fn Next(
        &self,
        celt: u32,
        commands: *mut Option<IExplorerCommand>,
        fetched: *mut u32,
    ) -> HRESULT {
        if commands.is_null() {
            return E_POINTER;
        }
        let mut written = 0u32;
        while written < celt {
            let index = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(action) = self.actions.get(index).copied() else {
                break;
            };
            let command: IExplorerCommand = VoidZipCommand { action }.into();
            unsafe {
                commands.add(written as usize).write(Some(command));
            }
            written += 1;
        }
        if !fetched.is_null() {
            unsafe {
                fetched.write(written);
            }
        }
        if written == celt { S_OK } else { S_FALSE }
    }

    fn Skip(&self, celt: u32) -> windows::core::Result<()> {
        self.next.fetch_add(celt as usize, Ordering::Relaxed);
        Ok(())
    }

    fn Reset(&self) -> windows::core::Result<()> {
        self.next.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IEnumExplorerCommand> {
        let clone = CommandEnumerator {
            actions: self.actions.clone(),
            next: AtomicUsize::new(self.next.load(Ordering::Relaxed)),
        };
        Ok(clone.into())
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
        let command: IUnknown = VoidZipCommand {
            action: MenuAction::Root,
        }
        .into();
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
