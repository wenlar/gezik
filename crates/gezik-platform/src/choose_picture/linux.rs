//! Linux: the desktop portal's file chooser (`linux::portal`), else zenity, else kdialog.

use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::Chosen;
use crate::linux::{mime, portal};
use crate::process::ChildProcess;

/// The portal's connection: closed, the portal closes the dialog.
pub struct Dialog(Arc<Mutex<Option<UnixStream>>>, Arc<AtomicBool>);

impl Drop for Dialog {
    fn drop(&mut self) {
        self.1.store(true, SeqCst);
        portal::hang_up(&self.0);
    }
}

pub fn open(
    window: &impl HasWindowHandle,
    folders: Vec<PathBuf>,
    stop: Arc<AtomicBool>,
    done: impl FnOnce(Chosen) + Send + 'static,
) -> Result<Dialog, String> {
    // shortcut: on Wayland the dialog has no parent (it is not modal); that takes the
    // xdg-foreign protocol, a crate more.
    let parent = match window.window_handle().map_err(|e| e.to_string())?.as_raw() {
        RawWindowHandle::Xlib(h) => format!("x11:{:x}", h.window),
        RawWindowHandle::Xcb(h) => format!("x11:{:x}", h.window.get()),
        _ => String::new(),
    };
    let dialog = Dialog(Arc::default(), stop);
    let (slot, stop) = (dialog.0.clone(), dialog.1.clone());
    std::thread::Builder::new()
        .name("gezik-choose".into())
        .spawn(move || {
            let folder = folders.iter().find(|folder| folder.is_dir()).map(PathBuf::as_path);
            done(match portal::choose_picture(&parent, folder, &slot, &stop) {
                Ok(chosen) => Ok(chosen),
                Err(_) if stop.load(SeqCst) => Ok(None),
                Err(why) => {
                    eprintln!("gezik: no file chooser portal: {why:?}");
                    with_program(folder, &stop)
                }
            });
        })
        .map(|_| dialog)
        .map_err(|e| e.to_string())
}

fn with_program(folder: Option<&Path>, stop: &AtomicBool) -> Chosen {
    let Some(program) = ["zenity", "kdialog"].into_iter().find(|program| mime::on_path(program)) else {
        return Err(gezik_i18n::t!("install zenity or kdialog, or type the path").into_owned());
    };
    let failed = |err: std::io::Error| format!("{program}: {err}");
    let mut child =
        ChildProcess::spawn(Path::new(program), portal::program_args(program, folder), None).map_err(failed)?;
    let Some(status) = child.wait_or_stop(|| stop.load(SeqCst)).map_err(failed)? else { return Ok(None) };
    match status.code() {
        Some(0) => Ok(child.stdout_lines().next().map(PathBuf::from)),
        Some(1) => Ok(None),
        _ => Err(format!("{program}: {}", child.stderr_text().trim())),
    }
}
