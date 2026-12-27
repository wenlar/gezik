//! Windows: IFileOpenDialog on a thread of its own, so that its message loop is not the UI
//! thread's; owned by the window, which Windows disables meanwhile.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IBindCtx,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, IsWindowVisible, KillTimer, PostMessageW, SetTimer, WM_CLOSE,
};
use windows::core::{BOOL, HRESULT, HSTRING, PCWSTR};

use super::{Chosen, patterns};

pub struct Dialog;

thread_local! {
    /// The dialog thread's: the dialog is no longer wanted.
    static STOP: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub fn open(
    window: &impl HasWindowHandle,
    folders: Vec<PathBuf>,
    stop: Arc<AtomicBool>,
    done: impl FnOnce(Chosen) + Send + 'static,
) -> Result<Dialog, String> {
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else { return Err("not a Win32 window".into()) };
    let owner = win32.hwnd.get();
    std::thread::Builder::new()
        .name("gezik-choose".into())
        .spawn(move || {
            STOP.with(|s| *s.borrow_mut() = Some(stop.clone()));
            // SAFETY: COM is set up for this thread around everything `show` makes.
            let chosen = unsafe {
                let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
                let chosen = show(owner, &folders, &stop).map_err(|err| err.message());
                if com {
                    CoUninitialize();
                }
                chosen
            };
            done(chosen);
        })
        .map(|_| Dialog)
        .map_err(|e| e.to_string())
}

/// The dialog, not shown yet.
unsafe fn prepare(folders: &[PathBuf]) -> windows::core::Result<IFileOpenDialog> {
    // SAFETY: every string lives through its call.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let (name, spec) = (HSTRING::from(&*gezik_i18n::t!("Pictures")), HSTRING::from(patterns(";")));
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }])?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR)?;
        if let Some(folder) = folders.iter().find(|folder| folder.is_dir())
            && let Ok(folder) = item(folder)
        {
            let _ = dialog.SetFolder(&folder);
        }
        Ok(dialog)
    }
}

unsafe fn show(owner: isize, folders: &[PathBuf], stop: &AtomicBool) -> windows::core::Result<Option<PathBuf>> {
    // SAFETY: the path's memory is freed once.
    unsafe {
        let dialog = prepare(folders)?;
        if stop.load(SeqCst) {
            return Ok(None);
        }
        // The dialog's own message loop calls it while the dialog is up.
        let timer = SetTimer(None, 0, 100, Some(close_when_stopped));
        let shown = dialog.Show(Some(HWND(owner as *mut _)));
        let _ = KillTimer(None, timer);
        match shown {
            Err(err) if err.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
            shown => shown?,
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(Some(text?.into()))
    }
}

unsafe fn item(path: &Path) -> windows::core::Result<IShellItem> {
    // The Shell takes no `/`.
    let text = HSTRING::from(path.to_string_lossy().replace('/', "\\"));
    // SAFETY: the string lives through the call.
    unsafe { SHCreateItemFromParsingName(&text, None::<&IBindCtx>) }
}

unsafe extern "system" fn close_when_stopped(_: HWND, _: u32, _: usize, _: u32) {
    if STOP.with(|s| s.borrow().as_ref().is_some_and(|stop| stop.load(SeqCst))) {
        // SAFETY: this thread's windows are the dialog and the message boxes it opened.
        let _ = unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(close), LPARAM(0)) };
    }
}

unsafe extern "system" fn close(window: HWND, _: LPARAM) -> BOOL {
    // SAFETY: a window of this thread; closing the dialog is cancelling it.
    unsafe {
        if IsWindowVisible(window).as_bool() {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    true.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only made, never shown.
    #[test]
    fn the_dialog_starts_in_the_first_folder_there_is() {
        let folder = std::env::temp_dir().join(format!("gezik choose Çiçek 海 {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // SAFETY: COM is set up for this test's thread; the name's memory is freed once.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let dialog = prepare(&[folder.join("gone"), folder.clone(), std::env::temp_dir()]).unwrap();
            assert!(dialog.GetOptions().unwrap().contains(FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST));
            let name = dialog.GetFolder().unwrap().GetDisplayName(SIGDN_FILESYSPATH).unwrap();
            assert_eq!(PathBuf::from(name.to_string().unwrap()).file_name(), folder.file_name());
            CoTaskMemFree(Some(name.0 as *const _));
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
}
