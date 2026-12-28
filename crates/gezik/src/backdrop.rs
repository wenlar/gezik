//! The picture behind the main window (`[layout] background-picture`, off by default).
//!
//! Each window keeps one opaque copy: scaled to its size in pixels as `background-fit` says, the theme's
//! background mixed in already, so drawing it is copying pixels and a line it covers draws
//! nothing under it. A thread decodes the file for each new size, picture, fit, opacity or theme
//! background, once those have held still for [`SETTLE`]; the decoded original goes with it.
//! While a new size is on its way the old copy is stretched over the window (app.slint).

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use gezik_config::theme::ResolvedTheme;
use gezik_config::theme_rules::muted_on_picture;
use gezik_config::{Color, Warning};
use gezik_core::view::PictureFit;
use gezik_i18n::t;
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::windows::{self, Slot, WindowId};
use crate::{AppWindow, Theme, theme_bridge};

/// Changes closer together than this (a resize, a dragged slider) decode the picture once.
const SETTLE: Duration = Duration::from_millis(150);

/// What a copy is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Wanted {
    path: PathBuf,
    fit: PictureFit,
    percent: u32,
    ground: Color,
    size: (u32, u32),
}

/// A window's picture.
#[derive(Default)]
pub struct Backdrop {
    timer: Timer,
    /// The copy shown or being made; a thread whose `Weak` of it is dead makes nothing.
    wanted: RefCell<Option<Arc<Wanted>>>,
}

thread_local! {
    /// The windows with a picture; none while the setting is empty.
    pub(crate) static CURRENT: Slot<Rc<Backdrop>> = const { Slot::new() };
}

/// The current window's settings, theme or size changed: its picture follows.
pub fn refresh(window: &AppWindow) {
    let id = windows::current();
    let old = CURRENT.with(|c| c.get(id));
    let Some((wanted, theme)) = wanted(window) else {
        if old.is_some() {
            hide(window);
            CURRENT.with(|c| c.forget(id));
        }
        return;
    };
    let backdrop = old.unwrap_or_else(|| {
        let new = Rc::<Backdrop>::default();
        CURRENT.with(|c| c.set(id, new.clone()));
        new
    });
    // The old theme's background is in the copy's pixels: the new theme's text might not be
    // readable on it.
    if backdrop.wanted.borrow().as_ref().is_some_and(|old| old.ground != wanted.ground) {
        backdrop.wanted.take();
        hide(window);
    }
    if window.global::<Theme>().get_backdrop() {
        // The theme was just applied anew.
        set_muted(window, &theme, wanted.percent);
    }
    backdrop.timer.start(TimerMode::SingleShot, SETTLE, windows::bind_mut(load));
}

/// What the settings, the theme and the window's size ask for; `None` without a picture.
fn wanted(window: &AppWindow) -> Option<(Wanted, ResolvedTheme)> {
    let loaded = windows::loaded()?;
    let settings = &loaded.settings;
    if settings.background_picture.is_empty() {
        return None;
    }
    let theme = theme_bridge::current()?;
    let size = window.window().size();
    let wanted = Wanted {
        path: gezik_config::paths::background_path(
            &settings.background_picture,
            windows::config().as_ref().map_or(std::path::Path::new(""), |store| store.local_dir()),
        ),
        fit: settings.background_fit,
        percent: settings.background_opacity,
        ground: theme.colors.background,
        size: (size.width, size.height),
    };
    Some((wanted, theme))
}

/// Makes the current window's copy anew if it is not the one wanted.
fn load() {
    let id = windows::current();
    let Some(backdrop) = CURRENT.with(|c| c.get(id)) else { return };
    let Some((wanted, _)) = windows::with_window(id, wanted).flatten() else { return };
    // No size yet (the window is not shown), or none now (minimized): its next one comes here.
    if wanted.size.0 == 0 || wanted.size.1 == 0 || backdrop.wanted.borrow().as_deref() == Some(&wanted) {
        return;
    }
    let wanted = Arc::new(wanted);
    let job = Arc::downgrade(&wanted);
    *backdrop.wanted.borrow_mut() = Some(wanted);
    let spawned = std::thread::Builder::new().name("gezik-backdrop".into()).spawn(move || work(id, &job));
    if let Err(err) = spawned {
        eprintln!("gezik: background picture: {err}");
        backdrop.wanted.take();
    }
}

/// On its own thread: one picture is decoded at a time (each may take 256 MB meanwhile).
fn work(id: WindowId, job: &Weak<Wanted>) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = gezik_config::lock(&ONE);
    let Some(wanted) = job.upgrade() else { return };
    let made = gezik_platform::decode_fitted(&wanted.path, wanted.size.0, wanted.size.1, wanted.fit)
        .map(|picture| blend(&picture.pixels, wanted.size, wanted.ground, wanted.percent));
    windows::post(id, move || done(&wanted, made));
}

/// Back on the UI thread, in the window the copy is for.
fn done(wanted: &Arc<Wanted>, made: Result<SharedPixelBuffer<Rgb8Pixel>, String>) {
    let id = windows::current();
    let Some(backdrop) = CURRENT.with(|c| c.get(id)) else { return };
    if !backdrop.wanted.borrow().as_ref().is_some_and(|now| Arc::ptr_eq(now, wanted)) {
        return;
    }
    windows::with_window(id, |window| match made {
        Ok(copy) => {
            window.set_backdrop(Image::from_rgb8(copy));
            window.set_backdrop_contained(wanted.fit == PictureFit::Contain);
            window.set_backdrop_stretched(wanted.fit == PictureFit::Stretch);
            window.global::<Theme>().set_backdrop(true);
            if let Some(theme) = theme_bridge::current() {
                set_muted(window, &theme, wanted.percent);
            }
        }
        Err(err) => {
            hide(window);
            // The next change of the settings or the size tries again.
            backdrop.wanted.take();
            let said = t!("Cannot read {0}: {1}", wanted.path.display(), err);
            crate::add_warning(Warning::new("settings.toml", format!("layout.background-picture: {said}")));
        }
    });
}

/// The plain background again.
fn hide(window: &AppWindow) {
    window.set_backdrop(Image::default());
    window.global::<Theme>().set_backdrop(false);
    if let Some(theme) = theme_bridge::current() {
        set_muted(window, &theme, 0);
    }
}

fn set_muted(window: &AppWindow, theme: &ResolvedTheme, percent: u32) {
    let c = if percent == 0 { theme.colors.foreground_muted } else { muted_on_picture(&theme.colors, percent) };
    window.global::<Theme>().set_foreground_muted(slint::Color::from_argb_u8(c.a, c.r, c.g, c.b));
}

/// `percent` of the RGBA picture over `ground` (less where it is transparent), opaque.
fn blend(rgba: &[u8], (width, height): (u32, u32), ground: Color, percent: u32) -> SharedPixelBuffer<Rgb8Pixel> {
    const WHOLE: u32 = 255 * 100;
    let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    for (to, &[r, g, b, a]) in out.make_mut_slice().iter_mut().zip(rgba.as_chunks::<4>().0) {
        let share = u32::from(a) * percent;
        let mix = |picture: u8, ground: u8| {
            ((u32::from(picture) * share + u32::from(ground) * (WHOLE - share) + WHOLE / 2) / WHOLE) as u8
        };
        *to = Rgb8Pixel { r: mix(r, ground.r), g: mix(g, ground.g), b: mix(b, ground.b) };
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gezik_config::settings::Settings;
    use gezik_config::store::{ConfigFiles, ConfigStore, Loaded, resolve};
    use slint::platform::software_renderer::{
        LineBufferProvider, MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, TargetPixel,
    };
    use slint::platform::{WindowAdapter, WindowEvent};

    use super::*;
    use crate::windows::tests::{last_adapter, platform_with_loop, turn, whole_window, window};

    const DARK: Color = Color { r: 0x1b, g: 0x1c, b: 0x20, a: 255 };

    #[test]
    fn the_copy_is_the_theme_s_background_with_a_share_of_the_picture() {
        let rgba = [255, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 0, 255, 255, 255, 128];
        let copy = |percent| -> Vec<[u8; 3]> {
            blend(&rgba, (4, 1), DARK, percent).as_slice().iter().map(|p| [p.r, p.g, p.b]).collect()
        };
        assert_eq!(copy(0), [[0x1b, 0x1c, 0x20]; 4]);
        // 27 + (255 - 27) * 0.2 = 72.6; half of that share where the picture is half transparent.
        assert_eq!(copy(20), [[73, 73, 77], [22, 22, 26], [27, 28, 32], [50, 51, 54]]);
        assert_eq!(copy(100)[..3], [[255, 255, 255], [0, 0, 0], [27, 28, 32]]);
    }

    /// The settings as if settings.toml had `path` (and the dark theme).
    fn set(window: &AppWindow, path: &str) {
        set_fitted(window, path, PictureFit::Cover);
    }

    fn set_fitted(window: &AppWindow, path: &str, background_fit: PictureFit) {
        let settings = Settings { background_picture: path.to_owned(), background_fit, ..Settings::default() };
        let loaded = Loaded { settings, ..resolve(&ConfigFiles::default(), true) };
        windows::set_loaded(loaded.clone());
        theme_bridge::apply(window, loaded.theme.as_ref().unwrap());
    }

    /// What the thread for the copy asked for now would hand back (tests have no event loop).
    fn arrive() -> Arc<Wanted> {
        load();
        let backdrop = CURRENT.with(Slot::current).unwrap();
        let wanted = backdrop.wanted.borrow().clone().unwrap();
        let made = gezik_platform::decode_fitted(&wanted.path, wanted.size.0, wanted.size.1, wanted.fit)
            .map(|picture| blend(&picture.pixels, wanted.size, wanted.ground, wanted.percent));
        done(&wanted, made);
        wanted
    }

    #[test]
    fn the_picture_follows_the_settings_and_a_bad_file_leaves_the_plain_background() {
        let dir = std::env::temp_dir().join(format!("gezik-backdrop-flow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (good, bad) = (dir.join("good.png"), dir.join("bad.png"));
        image::RgbImage::from_pixel(8, 4, image::Rgb([255, 255, 255])).save(&good).unwrap();
        std::fs::write(&bad, b"\x89PNG\r\n\x1a\nnot really").unwrap();
        let (_, weak) = window();
        let window = weak.upgrade().unwrap();
        let theme = window.global::<Theme>();
        let shown = || {
            let size = window.get_backdrop().size();
            (theme.get_backdrop(), size.width, size.height)
        };
        last_adapter().set_size(slint::PhysicalSize::new(64, 48));

        set(&window, "");
        assert_eq!(CURRENT.with(Slot::len), 0, "off: nothing is kept");
        let plain = theme.get_foreground_muted();

        set(&window, good.to_str().unwrap());
        assert_eq!(shown(), (false, 0, 0), "nothing until the copy is made");
        let first = arrive();
        assert_eq!(shown(), (true, 64, 48));
        assert_ne!(theme.get_foreground_muted(), plain, "muted text is made readable");
        load();
        assert!(Arc::ptr_eq(&first, &CURRENT.with(Slot::current).unwrap().wanted.borrow().clone().unwrap()));

        // Another size: the old copy stays until the new one is there; a late old one is dropped.
        last_adapter().set_size(slint::PhysicalSize::new(100, 48));
        arrive();
        done(&first, Ok(SharedPixelBuffer::new(64, 48)));
        assert_eq!(shown(), (true, 100, 48));

        // Another fit, live: a new copy; what is free of the picture is exactly the background.
        set_fitted(&window, good.to_str().unwrap(), PictureFit::Contain);
        assert!(shown().0 && !window.get_backdrop_contained(), "the old copy until then");
        last_adapter().set_size(slint::PhysicalSize::new(100, 100));
        let wanted = arrive();
        assert!(window.get_backdrop_contained());
        let ground = Rgb8Pixel { r: wanted.ground.r, g: wanted.ground.g, b: wanted.ground.b };
        for (y, line) in window.get_backdrop().to_rgb8().unwrap().as_slice().chunks(100).enumerate() {
            let plain = line.iter().filter(|p| **p == ground).count();
            assert_eq!(plain, if (25..75).contains(&y) { 0 } else { 100 }, "line {y}");
        }
        set_fitted(&window, good.to_str().unwrap(), PictureFit::Stretch);
        arrive();
        assert!(window.get_backdrop_stretched() && !window.get_backdrop_contained());
        assert!(window.get_backdrop().to_rgb8().unwrap().as_slice().iter().all(|p| *p != ground));

        // Another theme: its text is not drawn on the old theme's copy.
        let light = gezik_config::theme::resolve_theme("light", &Default::default(), &mut Vec::new()).unwrap();
        theme_bridge::apply(&window, &light);
        assert_eq!(shown(), (false, 0, 0));
        arrive();
        assert!(theme.get_backdrop());

        for path in [&bad, &dir.join("missing.png")] {
            set(&window, path.to_str().unwrap());
            arrive();
            assert_eq!(shown(), (false, 0, 0), "{path:?}");
            assert_eq!(theme.get_foreground_muted(), plain);
            assert!(window.get_notice().contains("layout.background-picture"), "{}", window.get_notice());
        }

        set(&window, good.to_str().unwrap());
        arrive();
        set(&window, "");
        assert_eq!((shown(), CURRENT.with(Slot::len)), ((false, 0, 0), 0));
        assert_eq!(theme.get_foreground_muted(), plain);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The copy is drawn a pixel for a pixel whatever the scale factor.
    #[test]
    fn the_copy_is_drawn_unscaled() {
        let (_, weak) = window();
        let window = weak.upgrade().unwrap();
        window.show().unwrap();
        let adapter = last_adapter();
        for (scale, w, h) in [(1.0, 901, 603), (1.25, 1127, 751), (1.5, 1351, 907), (2.25, 2027, 1355)] {
            adapter.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
            adapter.set_size(slint::PhysicalSize::new(w, h));
            let mut copy = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
            for (i, p) in copy.make_mut_slice().iter_mut().enumerate() {
                let i = i as u32;
                *p = Rgb8Pixel { r: (i % w % 251) as u8, g: (i / w % 241) as u8, b: 7 };
            }
            window.set_backdrop(Image::from_rgb8(copy.clone()));
            window.global::<Theme>().set_backdrop(true);
            for (contained, stretched) in [(false, false), (true, false), (false, true)] {
                window.set_backdrop_contained(contained);
                window.set_backdrop_stretched(stretched);
                turn();
                let mut frame = vec![Pixel(0); (w * h) as usize];
                adapter.request_redraw();
                draw(&adapter, &mut frame, w as usize, RepaintBufferType::NewBuffer);
                let same = frame.iter().zip(copy.as_slice()).filter(|(f, c)| f.0 == Pixel::from_rgb(c.r, c.g, c.b).0);
                let same = same.count() * 100 / frame.len();
                assert!(same > 80, "scale {scale}, {contained} {stretched}: {same} % shows the copy as it is");
            }
        }
    }

    /// While a resize waits, a contained picture's old copy lies whole in the new shape, and
    /// beside it is the theme's background as in the copy.
    #[test]
    fn beside_a_contained_picture_s_old_copy_is_the_background() {
        let (_, weak) = window();
        let window = weak.upgrade().unwrap();
        let theme = window.global::<Theme>();
        theme.set_background(slint::Color::from_rgb_u8(1, 2, 3));
        theme.set_chrome(slint::Color::from_rgb_u8(200, 0, 0));
        window.show().unwrap();
        let adapter = last_adapter();
        let mut copy = SharedPixelBuffer::<Rgb8Pixel>::new(400, 600);
        copy.make_mut_slice().fill(Rgb8Pixel { r: 9, g: 99, b: 9 });
        window.set_backdrop(Image::from_rgb8(copy));
        window.set_backdrop_contained(true);
        theme.set_backdrop(true);
        let (w, h) = (1200_usize, 600_usize);
        adapter.set_size(slint::PhysicalSize::new(w as u32, h as u32));
        turn();
        let mut frame = vec![Pixel(0); w * h];
        draw(&adapter, &mut frame, w, RepaintBufferType::NewBuffer);
        let count = |from: usize, to: usize, (r, g, b)| {
            let line = |y: usize| frame[y * w + from..y * w + to].iter();
            (0..h).flat_map(line).filter(|p| **p == Pixel::from_rgb(r, g, b)).count() * 100 / ((to - from) * h)
        };
        assert!(count(400, 800, (9, 99, 9)) > 60, "{} %", count(400, 800, (9, 99, 9)));
        for (from, to) in [(0, 400), (800, w)] {
            assert_eq!(count(from, to, (9, 99, 9)) + count(from, to, (200, 0, 0)), 0);
            assert!(count(from, to, (1, 2, 3)) > 50, "{} %", count(from, to, (1, 2, 3)));
        }
    }

    /// The pixel the Windows build draws in (vendor's `SoftBufferPixel`).
    #[derive(Clone, Copy, PartialEq)]
    struct Pixel(u32);

    impl TargetPixel for Pixel {
        fn blend(&mut self, color: PremultipliedRgbaColor) {
            let [alpha, red, green, blue] = self.0.to_be_bytes();
            let mut c = PremultipliedRgbaColor { alpha, red, green, blue };
            c.blend(color);
            self.0 = u32::from_be_bytes([c.alpha, c.red, c.green, c.blue]);
        }

        fn from_rgb(r: u8, g: u8, b: u8) -> Self {
            Pixel(u32::from_be_bytes([255, r, g, b]))
        }

        fn background() -> Self {
            Pixel(0)
        }
    }

    /// Draws line by line, as on Windows: into a whole frame, or (stride 0) every line into one.
    struct Lines<'a>(&'a mut [Pixel], usize);

    impl LineBufferProvider for &mut Lines<'_> {
        type TargetPixel = Pixel;
        fn process_line(&mut self, line: usize, range: std::ops::Range<usize>, draw: impl FnOnce(&mut [Pixel])) {
            draw(&mut self.0[line * self.1..][range]);
        }
    }

    fn draw(window: &MinimalSoftwareWindow, to: &mut [Pixel], stride: usize, repaint: RepaintBufferType) -> Duration {
        let mut took = Duration::ZERO;
        window.draw_if_needed(|renderer| {
            renderer.set_repaint_buffer_type(repaint);
            let start = Instant::now();
            renderer.render_by_line(&mut Lines(to, stride));
            took = start.elapsed();
        });
        took
    }

    /// A folder for the runs below, with `files` files, a picture and `settings` as its config.
    fn prepare(files: usize, settings: &str) -> (PathBuf, ConfigStore) {
        let root = std::env::temp_dir().join(format!("gezik-backdrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("files")).unwrap();
        for i in 0..files {
            std::fs::write(root.join("files").join(format!("file {i:04}.txt")), "x").unwrap();
        }
        // Strong contrast: a bright sky, a white sun, black hills.
        let picture = image::RgbImage::from_fn(1920, 1080, |x, y| {
            let (fx, fy) = (f64::from(x), f64::from(y));
            let hills = 700.0 + 180.0 * (fx / 210.0).sin() + 60.0 * (fx / 47.0).sin();
            image::Rgb(if fy > hills {
                [0, 0, 0]
            } else if (fx - 1300.0).hypot(fy - 330.0) < 190.0 {
                [255, 255, 255]
            } else {
                [255, (90.0 + fy / 5.0) as u8, (200.0 - fy / 6.0) as u8]
            })
        });
        picture.save(root.join("picture.png")).unwrap();
        let store = ConfigStore::new(root.join("config"));
        store.ensure_initialized().unwrap();
        write_settings(&store, &root, settings);
        (root, store)
    }

    fn write_settings(store: &ConfigStore, root: &std::path::Path, settings: &str) {
        let text = settings.replace("PICTURE", &root.join("picture.png").display().to_string());
        std::fs::write(store.shared_dir().join("settings.toml"), text).unwrap();
    }

    fn turns(n: usize) {
        for _ in 0..n {
            turn();
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn private_kb() -> String {
        let script = format!("(Get-Process -Id {}).PrivateMemorySize64 / 1KB", std::process::id());
        let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &script]).output();
        out.map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned()).unwrap_or_default()
    }

    /// The cost of a frame and the memory (docs/superpowers/notes/parts/background-image.md).
    /// `BACKDROP_SETTINGS`: settings.toml's text, PICTURE for the picture's path. Alone:
    /// `cargo test --profile measure -p gezik --bin gezik backdrop::tests::measure -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn measure() {
        platform_with_loop();
        let (root, store) = prepare(5000, &std::env::var("BACKDROP_SETTINGS").unwrap_or_default());
        let (window, _process) = whole_window(&store, root.join("files"));
        let adapter = last_adapter();
        for (w, h) in [(900_u32, 600_u32), (2560, 1440)] {
            adapter.set_size(slint::PhysicalSize::new(w, h));
            refresh(&window);
            let mut line = vec![Pixel(0); w as usize];
            for _ in 0..80 {
                turns(1);
                draw(&adapter, &mut line, 0, RepaintBufferType::ReusedBuffer);
            }
            let memory = private_kb();
            let mut full: Vec<_> = (0..200)
                .map(|_| {
                    adapter.request_redraw();
                    draw(&adapter, &mut line, 0, RepaintBufferType::NewBuffer)
                })
                .collect();
            let position = slint::LogicalPosition::new(w as f32 * 0.6, h as f32 * 0.6);
            adapter.window().dispatch_event(WindowEvent::PointerMoved { position });
            let mut scrolled = Vec::new();
            for i in 0..1200 {
                let delta_y = if i % 200 < 100 { -60.0 } else { 60.0 };
                adapter.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y });
                turn();
                scrolled.push(draw(&adapter, &mut line, 0, RepaintBufferType::ReusedBuffer));
            }
            full.sort();
            scrolled.sort();
            println!(
                "{w}x{h}, picture {}: whole frame {:?}, scroll frame {:?} (p90 {:?}), private {memory} KB",
                window.global::<Theme>().get_backdrop(),
                full[full.len() / 2],
                scrolled[scrolled.len() / 2],
                scrolled[scrolled.len() * 9 / 10],
            );
        }
        drop(windows::Release);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Pictures of the window and Settings, to look at, into the folder `BACKDROP_OUT`.
    #[test]
    #[ignore = "writes pictures"]
    fn pictures() {
        let out = PathBuf::from(std::env::var("BACKDROP_OUT").expect("BACKDROP_OUT"));
        platform_with_loop();
        let (root, store) = prepare(60, "");
        for (name, color) in [("photo.png", [200, 60, 60]), ("scan.png", [60, 90, 200])] {
            image::RgbImage::from_pixel(300, 200, image::Rgb(color)).save(root.join("files").join(name)).unwrap();
        }
        for name in ["Documents", "Holiday 2026", "Work"] {
            std::fs::create_dir(root.join("files").join(name)).unwrap();
        }
        let (window, process) = whole_window(&store, root.join("files"));
        let adapter = last_adapter();
        let apply = |settings: &str| {
            write_settings(&store, &root, settings);
            let fresh = store.read_files();
            *process.files.lock().unwrap() = fresh;
            crate::apply_config(&process.files.lock().unwrap());
        };
        let save = |adapter: &MinimalSoftwareWindow, name: &str, (w, h): (u32, u32)| {
            adapter.set_size(slint::PhysicalSize::new(w, h));
            refresh(&window);
            let mut frame = vec![Pixel(0); (w * h) as usize];
            for _ in 0..40 {
                turns(1);
                draw(adapter, &mut frame, w as usize, RepaintBufferType::ReusedBuffer);
            }
            let partial = frame.clone();
            adapter.request_redraw();
            draw(adapter, &mut frame, w as usize, RepaintBufferType::NewBuffer);
            assert!(partial == frame, "{name}: the partial frames add up to the whole one");
            let png = image::RgbImage::from_fn(w, h, |x, y| {
                let [_, r, g, b] = frame[(y * w + x) as usize].0.to_be_bytes();
                image::Rgb([r, g, b])
            });
            png.save(out.join(format!("{name}.png"))).unwrap();
        };
        let size = (1100, 700);
        // A tall poster with a white frame and a circle: cut off, whole or distorted at a glance.
        let poster = root.join("poster.png");
        image::RgbImage::from_fn(600, 1000, |x, y| {
            let circle = (f64::from(x) - 300.0).hypot(f64::from(y) - 500.0) < 170.0;
            image::Rgb(if circle || !(30..570).contains(&x) || !(30..970).contains(&y) {
                [255, 255, 255]
            } else if y / 100 % 2 == 0 {
                [255, 120, 0]
            } else {
                [0, 90, 255]
            })
        })
        .save(&poster)
        .unwrap();
        for fit in ["cover", "contain", "stretch"] {
            let picture = format!("background-picture = '{}'\nbackground-fit = \"{fit}\"", poster.display());
            apply(&format!("theme = \"dark\"\n[layout]\n{picture}\nbackground-opacity = 35\n"));
            save(&adapter, &format!("dark-fit-{fit}"), size);
        }
        for theme in ["dark", "light"] {
            for mode in ["list", "grid"] {
                for (opacity, label) in [(0, "off"), (20, "default"), (35, "max")] {
                    let picture = match opacity {
                        0 => String::new(),
                        n => format!("[layout]\nbackground-picture = 'PICTURE'\nbackground-opacity = {n}\n"),
                    };
                    apply(&format!("theme = \"{theme}\"\n[view]\nmode = \"{mode}\"\n{picture}"));
                    save(&adapter, &format!("{theme}-{mode}-{label}"), size);
                }
            }
            // The list, scrolled: nothing of the rows shows under the header.
            apply(&format!("theme = \"{theme}\"\n[layout]\nbackground-picture = 'PICTURE'\nbackground-opacity = 35\n"));
            let position = slint::LogicalPosition::new(600.0, 400.0);
            adapter.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: -130.0 });
            save(&adapter, &format!("{theme}-list-scrolled"), size);
            crate::dual::open(None);
            save(&adapter, &format!("{theme}-two-panes-max"), size);
            // Settings, without a picture and with one.
            for (name, path) in [("settings-empty", ""), ("settings", "sea.jpg")] {
                apply(&format!("theme = \"{theme}\"\n[layout]\nbackground-picture = '{path}'\n"));
                crate::settings_window::tests::open_appearance();
                save(&last_adapter(), &format!("{theme}-{name}"), (820, 1300));
                crate::settings_window::close();
            }
            crate::dual::close();
        }
        drop(windows::Release);
        let _ = std::fs::remove_dir_all(&root);
    }
}
