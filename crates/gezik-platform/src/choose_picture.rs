//! The system's own open-file dialog, for the background picture (Settings ▸ Appearance):
//! Windows' IFileOpenDialog, macOS' NSOpenPanel, on Linux the desktop portal, else zenity or
//! kdialog. Nothing of it is loaded or runs before the button is pressed.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use raw_window_handle::HasWindowHandle;

#[cfg(all(unix, not(target_os = "macos")))]
#[path = "choose_picture/linux.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "choose_picture/macos.rs"]
mod imp;
#[cfg(windows)]
#[path = "choose_picture/windows.rs"]
mod imp;

/// What `picture::can_decode` takes: MIME types and file endings.
pub(crate) const TYPES: [(&str, &[&str]); 5] = [
    ("image/png", &["png"]),
    ("image/jpeg", &["jpg", "jpeg"]),
    ("image/webp", &["webp"]),
    ("image/gif", &["gif"]),
    ("image/bmp", &["bmp"]),
];

/// The choice (`None`: cancelled), or why there was no dialog.
pub type Chosen = Result<Option<PathBuf>, String>;

/// An open dialog. Dropped, the dialog closes and `done` is not called any more.
pub struct Choosing {
    stop: Arc<AtomicBool>,
    /// For its Drop.
    _dialog: imp::Dialog,
}

impl Drop for Choosing {
    fn drop(&mut self) {
        self.stop.store(true, SeqCst);
    }
}

/// Opens the dialog, modal to `window`, in the first of `folders` that exists. UI thread;
/// returns at once. `done` comes later, on any thread.
pub fn open(
    window: &impl HasWindowHandle,
    folders: Vec<PathBuf>,
    done: impl FnOnce(Chosen) + Send + 'static,
) -> Result<Choosing, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let done = move |chosen| {
        if !stopped.load(SeqCst) {
            done(chosen);
        }
    };
    Ok(Choosing { _dialog: imp::open(window, folders, stop.clone(), done)?, stop })
}

/// `*.png;*.jpg…`, the endings joined with `between`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn patterns(between: &str) -> String {
    let all: Vec<_> = TYPES.iter().flat_map(|(_, ends)| *ends).map(|end| format!("*.{end}")).collect();
    all.join(between)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_offers_what_gezik_decodes() {
        assert_eq!(patterns(";"), "*.png;*.jpg;*.jpeg;*.webp;*.gif;*.bmp");
        assert!(TYPES.iter().flat_map(|(_, ends)| *ends).all(|end| crate::can_decode(end)));
    }
}
