//! macOS: NSOpenPanel as a sheet of the window; the run loop goes on, so other windows draw.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel, NSView};
use objc2_foundation::{NSArray, NSString, NSURL};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{Chosen, TYPES};

pub struct Dialog {
    panel: Retained<NSOpenPanel>,
    ended: Rc<Cell<bool>>,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        if !self.ended.get() {
            // SAFETY: no sender. The sheet ends and its handler runs.
            unsafe { self.panel.cancel(None) };
        }
    }
}

#[allow(deprecated, reason = "setAllowedContentTypes needs objc2-uniform-type-identifiers 0.3")]
pub fn open(
    window: &impl HasWindowHandle,
    folders: Vec<PathBuf>,
    _: Arc<AtomicBool>,
    done: impl FnOnce(Chosen) + Send + 'static,
) -> Result<Dialog, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let handle = window.window_handle().map_err(|e| e.to_string())?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return Err("not an AppKit window".into()) };
    autoreleasepool(|_| {
        // SAFETY: winit's view lives as long as its window, which outlives this call.
        let view: Retained<NSView> =
            unsafe { Retained::retain(appkit.ns_view.as_ptr().cast::<NSView>()) }.ok_or("no view")?;
        let window = view.window().ok_or("no window")?;
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        // shortcut: looked at on the main thread, so a dead network folder holds it up; hand
        // the panel an unchecked folder if that ever shows.
        if let Some(folder) = folders.iter().find(|folder| folder.is_dir()).and_then(|folder| folder.to_str()) {
            panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&NSString::from_str(folder))));
        }
        let ends: Vec<_> = TYPES.iter().flat_map(|(_, ends)| *ends).map(|end| NSString::from_str(end)).collect();
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&ends)));
        let ended = Rc::new(Cell::new(false));
        // The handler comes once; a block may be called again as far as Rust knows.
        let done = RefCell::new(Some(done));
        let handler = RcBlock::new({
            let (panel, ended) = (panel.clone(), ended.clone());
            move |response: NSModalResponse| {
                ended.set(true);
                let Some(done) = done.borrow_mut().take() else { return };
                done(match response {
                    r if r == NSModalResponseOK => {
                        Ok(panel.URL().and_then(|url| url.path()).map(|path| path.to_string().into()))
                    }
                    r if r == NSModalResponseCancel => Ok(None),
                    _ => Err("NSOpenPanel".to_owned()),
                });
            }
        });
        panel.beginSheetModalForWindow_completionHandler(&window, &handler);
        Ok(Dialog { panel, ended })
    })
}
