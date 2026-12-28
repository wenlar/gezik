//! Gezik's own copy of the background picture: a picture chosen in Settings is copied into
//! `backgrounds/` in this computer's folder, and `[layout] background-picture` gets the copy's
//! bare name, so the picture stays when the original is moved or deleted. The copy the setting
//! named before goes with it; nothing else is ever removed. A path written by hand in
//! settings.toml is used where it is (`background_path`).

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gezik_config::paths::{BACKGROUNDS, background_path, is_background_name};
use gezik_config::schema::{Kind, literal};
use gezik_config::settings_writer::{SettingsChange, kept};
use gezik_config::store::ConfigStore;
use gezik_core::ops::names::next_free;
use gezik_i18n::t;
use gezik_platform::fs::describe;

/// `[layout]`'s key.
pub const KEY: &str = "background-picture";
/// A copy on its way; the next one overwrites what a crash left of it.
const TEMP: &str = "copying.tmp";
/// Most bytes of an original's name kept (room for ` (2)` within every system's 255).
const LONGEST: usize = 200;

pub enum Wish {
    /// This file, copied unless it is in the folder already.
    Keep(PathBuf),
    /// A change of the setting itself (Clear, Reset to Default, Only on This Computer).
    Write(SettingsChange),
}

/// The changes on their way: one at a time, the last one wins.
#[derive(Default)]
struct Keeper {
    last: AtomicU64,
    busy: AtomicUsize,
    one: Mutex<()>,
}

thread_local! {
    /// The UI thread's.
    static KEEPER: Arc<Keeper> = Arc::default();
}

/// Makes `wish` come true on a thread of its own. `done` gets the outcome there; it is not
/// called when a newer change took its place.
pub fn change(store: ConfigStore, wish: Wish, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    let keeper = KEEPER.with(Arc::clone);
    let turn = keeper.last.fetch_add(1, SeqCst) + 1;
    keeper.busy.fetch_add(1, SeqCst);
    let busy = Busy(keeper.clone());
    let spawned = std::thread::Builder::new().name("gezik-background".into()).spawn(move || {
        let keeper = &busy.0;
        let _one = gezik_config::lock(&keeper.one);
        let wanted = || keeper.last.load(SeqCst) == turn;
        if wanted() {
            let result = run(&store, wish, &wanted);
            if wanted() {
                done(result);
            }
        }
    });
    if let Err(err) = spawned {
        eprintln!("gezik: background picture: {err}");
    }
}

/// Counted until it is dropped, whatever happens to its thread.
struct Busy(Arc<Keeper>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, SeqCst);
    }
}

/// Waits (up to 5 s) for the changes on their way: before quitting.
pub fn flush() {
    let keeper = KEEPER.with(Arc::clone);
    let start = Instant::now();
    while keeper.busy.load(SeqCst) > 0 && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run(store: &ConfigStore, wish: Wish, wanted: &dyn Fn() -> bool) -> Result<(), String> {
    let folder = store.local_dir().join(BACKGROUNDS);
    let mut ours = store.written_backgrounds().unwrap_or_default();
    let mut made = None;
    let change = match wish {
        Wish::Write(change) => change,
        Wish::Keep(source) => {
            let (name, copied) = keep(&folder, &source, &ours).map_err(|why| {
                let title = t("setting:layout.background-picture", "Background picture");
                t!("{0}: {1} — not written", title, why)
            })?;
            made = copied.then(|| folder.join(&name));
            if !wanted() {
                made.map(fs::remove_file);
                return Ok(());
            }
            let value = literal(Kind::Path, &name);
            // Only a copy made here: a file already in the folder stays if the setting cannot be
            // written.
            if copied {
                ours.push(name);
            }
            SettingsChange::Value { table: Some("layout".to_owned()), key: KEY.to_owned(), value }
        }
    };
    let saved = store.save_settings(&change);
    // shortcut: with the sync folder away the change waits in memory and the old copy stays for
    // good; remember it with the waiting change if those copies ever add up.
    if !saved.as_ref().is_err_and(kept) {
        match store.written_backgrounds() {
            Some(now) => tidy(store.local_dir(), &ours, &now),
            // settings.toml does not read, so nothing was written.
            None if saved.is_err() => drop(made.map(fs::remove_file)),
            None => {}
        }
    }
    saved.map_err(|warning| warning.to_string())
}

/// Removes the copies in `ours` that no setting in `now` means any more.
fn tidy(local: &Path, ours: &[String], now: &[String]) {
    for name in ours.iter().filter(|name| is_background_name(name)) {
        let path = background_path(name, local);
        let used = now.iter().map(|text| background_path(text, local)).any(|other| {
            // Another spelling of the same name (case, 8.3) is the same file.
            other.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase()
                || gezik_platform::fs::same_entry(&other, &path) == Some(true)
        });
        if !used
            && let Err(err) = fs::remove_file(&path)
            && err.kind() != io::ErrorKind::NotFound
        {
            eprintln!("gezik: background picture: {}: {err}", path.display());
        }
    }
}

/// Copies `source` into `folder` under a free name; its name there, and whether it was copied
/// (not a file that is there already). Nothing is left behind on a failure.
fn keep(folder: &Path, source: &Path, named: &[String]) -> Result<(String, bool), String> {
    let said = |err: io::Error| describe(&err);
    let facts = fs::metadata(source).map_err(said)?;
    if !facts.is_file() {
        return Err(t!("not a file").into_owned());
    }
    let name = source.file_name().and_then(|name| name.to_str()).filter(|name| is_background_name(name));
    let inside = source.parent().and_then(|parent| parent.canonicalize().ok());
    if let Some(name) = name
        && inside.is_some()
        && inside == folder.canonicalize().ok()
    {
        gezik_platform::check_picture(source)?;
        return Ok((name.to_owned(), false));
    }
    if facts.len() > gezik_platform::MAX_DECODE_BYTES {
        return Err(t!("larger than {} MB", gezik_platform::MAX_DECODE_BYTES >> 20));
    }
    fs::create_dir_all(folder).map_err(said)?;
    let temp = folder.join(TEMP);
    let copied = copy(source, &temp).map_err(said).and_then(|()| gezik_platform::check_picture(&temp)).and_then(|()| {
        // A name no system refuses; else a plain one with the same ending.
        let ending = source.extension().and_then(|ext| ext.to_str()).filter(|ext| gezik_platform::can_decode(ext));
        let plain = format!("background.{}", ending.unwrap_or("png"));
        let name = name.filter(|name| name.len() <= LONGEST).unwrap_or(&plain);
        // A name the setting has already would be no change, so the new picture would not show.
        let taken = |name: &str| {
            folder.join(name).symlink_metadata().is_ok()
                || named.iter().any(|other| other.to_lowercase() == name.to_lowercase())
        };
        let name = if taken(name) { next_free(name, false, taken) } else { name.to_owned() };
        fs::rename(&temp, folder.join(&name)).map_err(said)?;
        Ok(name)
    });
    if copied.is_err() {
        let _ = fs::remove_file(&temp);
    }
    copied.map(|name| (name, true))
}

/// The bytes only: a read-only original's copy can still be removed.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut out = File::create(to)?;
    io::copy(&mut File::open(from)?, &mut out)?;
    out.sync_all()
}

#[cfg(test)]
mod tests {
    use gezik_config::paths::Dirs;

    use super::*;

    struct Place {
        root: PathBuf,
        store: ConfigStore,
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Place {
        fn new(name: &str) -> Place {
            let root = std::env::temp_dir().join(format!("gezik-background-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("mine")).unwrap();
            let store = ConfigStore::new(root.join("config"));
            store.ensure_initialized().unwrap();
            Place { root, store }
        }

        /// A picture of the user's, `shade` telling it from others.
        fn picture(&self, name: &str, shade: u8) -> PathBuf {
            let path = self.root.join("mine").join(name);
            image::RgbImage::from_pixel(4, 4, image::Rgb([shade; 3]))
                .save_with_format(&path, image::ImageFormat::Png)
                .unwrap();
            path
        }

        fn choose(&self, path: &Path) -> Result<(), String> {
            run(&self.store, Wish::Keep(path.to_owned()), &|| true)
        }

        fn clear(&self) -> Result<(), String> {
            run(&self.store, Wish::Write(value("\"\"")), &|| true)
        }

        fn write_by_hand(&self, picture: &str) {
            let text = format!("[layout]\nbackground-picture = '{picture}'\n");
            fs::write(self.store.shared_dir().join("settings.toml"), text).unwrap();
        }

        fn setting(&self) -> String {
            self.store.written_backgrounds().unwrap().concat()
        }

        /// The files in the folder.
        fn kept(&self) -> Vec<String> {
            let Ok(entries) = fs::read_dir(self.store.local_dir().join(BACKGROUNDS)) else { return Vec::new() };
            let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }

        fn in_folder(&self, name: &str) -> PathBuf {
            self.store.local_dir().join(BACKGROUNDS).join(name)
        }
    }

    fn value(literal: &str) -> SettingsChange {
        SettingsChange::Value { table: Some("layout".into()), key: KEY.into(), value: Some(literal.into()) }
    }

    #[test]
    fn a_chosen_picture_is_copied_and_outlives_the_original() {
        let place = Place::new("copy");
        let original = place.picture("Çiçek 'ığ' 海.png", 9);
        let bytes = fs::read(&original).unwrap();
        place.choose(&original).unwrap();
        assert_eq!((place.setting().as_str(), place.kept()), ("Çiçek 'ığ' 海.png", vec!["Çiçek 'ığ' 海.png".into()]));
        fs::remove_file(&original).unwrap();
        let shown = background_path(&place.setting(), place.store.local_dir());
        assert_eq!(fs::read(&shown).unwrap(), bytes, "byte for byte");
        assert!(gezik_platform::decode_fitted(&shown, 4, 4, Default::default()).is_ok());

        // Clear takes the copy too.
        place.clear().unwrap();
        assert_eq!((place.setting().as_str(), place.kept()), ("", vec![]));
        place.clear().unwrap();
    }

    #[test]
    fn a_taken_name_gets_a_number_and_only_the_old_copy_goes() {
        let place = Place::new("clash");
        let first = place.picture("sea.png", 1);
        place.choose(&first).unwrap();
        fs::write(place.in_folder("the user's.png"), "x").unwrap();
        // Another picture of the same name: the setting changes, so it shows.
        let second = place.picture("sea.png", 2);
        place.choose(&second).unwrap();
        assert_eq!(
            (place.setting().as_str(), place.kept()),
            ("sea (2).png", vec!["sea (2).png".into(), "the user's.png".into()])
        );
        assert_eq!(fs::read(place.in_folder("sea (2).png")).unwrap(), fs::read(&second).unwrap());
        assert!(second.exists());
        // A name set here whose file is missing (another computer's) counts as taken too.
        place.write_by_hand("SEA.png");
        place.choose(&second).unwrap();
        assert_eq!(place.setting(), "sea (3).png", "sea (2).png is no longer the setting's: it stays");
    }

    #[test]
    fn a_failure_keeps_the_old_picture_and_leaves_nothing_behind() {
        let place = Place::new("failure");
        place.choose(&place.picture("old.png", 1)).unwrap();
        let mine = place.root.join("mine");
        fs::write(mine.join("text.png"), "no picture").unwrap();
        let whole = fs::read(place.picture("whole.png", 3)).unwrap();
        fs::write(mine.join("cut.png"), &whole[..whole.len() / 2]).unwrap();
        File::create(mine.join("huge.png")).unwrap().set_len(gezik_platform::MAX_DECODE_BYTES + 1).unwrap();
        for bad in ["text.png", "cut.png", "huge.png", "missing.png", ""] {
            let why = place.choose(&mine.join(bad)).unwrap_err();
            assert!(why.starts_with("Background picture: "), "{bad}: {why}");
            assert_eq!((place.setting().as_str(), place.kept()), ("old.png", vec!["old.png".into()]), "{bad}");
        }
        // The setting cannot be written: its new copy goes again, the old one stays.
        let settings = place.store.shared_dir().join("settings.toml");
        fs::write(&settings, "[layout\nbroken").unwrap();
        assert!(place.choose(&mine.join("whole.png")).is_err());
        assert_eq!(place.kept(), ["old.png"]);
        fs::write(&settings, "layout = 5\n").unwrap();
        for picture in [mine.join("whole.png"), place.in_folder("old.png")] {
            assert!(place.choose(&picture).is_err());
            assert_eq!(place.kept(), ["old.png"], "{picture:?}");
        }
    }

    #[test]
    fn a_picture_in_the_folder_is_not_copied_onto_itself() {
        let place = Place::new("inside");
        place.choose(&place.picture("sea.png", 1)).unwrap();
        place.choose(&place.in_folder("sea.png")).unwrap();
        assert_eq!((place.setting().as_str(), place.kept()), ("sea.png", vec!["sea.png".into()]));
        if cfg!(windows) {
            place.choose(&place.in_folder("SEA.png")).unwrap();
            assert_eq!(place.kept(), ["sea.png"], "another spelling of the same file");
        }
        fs::copy(place.picture("land.png", 2), place.in_folder("land.png")).unwrap();
        place.choose(&place.in_folder("land.png")).unwrap();
        assert_eq!((place.setting().as_str(), place.kept()), ("land.png", vec!["land.png".into()]));
    }

    #[test]
    fn what_the_setting_named_by_path_or_trick_is_never_removed() {
        let place = Place::new("hostile");
        let precious = place.picture("precious.png", 1);
        let beside = place.store.local_dir().join("state.toml");
        fs::write(&beside, "").unwrap();
        let new = place.picture("new.png", 2);
        for text in [
            precious.to_str().unwrap(),
            "../state.toml",
            "..\\state.toml",
            "backgrounds/../state.toml",
            "state.toml",
            "..",
            ".",
            "{local}/state.toml",
            "new.png:stream",
            "C:precious.png",
        ] {
            place.write_by_hand(text);
            place.choose(&new).unwrap();
            place.write_by_hand(text);
            place.clear().unwrap();
            assert!(precious.exists() && beside.exists() && new.exists(), "{text}");
        }
        assert!(!is_background_name("{pictures}.png"));
    }

    #[test]
    fn a_name_no_system_takes_becomes_a_plain_one() {
        let place = Place::new("names");
        for name in ["{home}.png".to_owned(), format!("{}.png", "x".repeat(230))] {
            place.choose(&place.picture(&name, 1)).unwrap();
            assert!(place.setting().starts_with("background"), "{name}: {}", place.setting());
            assert_eq!(place.kept().len(), 1);
        }
    }

    /// A sync folder shares the name, not the picture; a copy settings.toml still names stays
    /// when only this computer's layer changes.
    #[test]
    fn with_a_sync_folder_the_copy_stays_on_this_computer() {
        let place = Place::new("sync");
        let (shared, local) = (place.root.join("shared"), place.root.join("local"));
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("settings.toml"), "").unwrap();
        let dirs = Dirs { shared: shared.clone(), local: local.clone(), portable: false, synced: true };
        let store = ConfigStore::with_dirs(dirs);
        let choose = |path: &Path| run(&store, Wish::Keep(path.to_owned()), &|| true).unwrap();
        choose(&place.picture("sea.png", 1));
        assert!(local.join(BACKGROUNDS).join("sea.png").exists() && !shared.join(BACKGROUNDS).exists());
        let own = |value: Option<&str>| SettingsChange::Local {
            table: Some("layout".into()),
            key: KEY.into(),
            value: value.map(str::to_owned),
        };
        run(&store, Wish::Write(own(Some("\"sea.png\""))), &|| true).unwrap();
        choose(&place.picture("land.png", 2));
        assert_eq!(store.written_backgrounds().unwrap(), ["sea.png", "land.png"]);
        assert!(local.join(BACKGROUNDS).join("sea.png").exists(), "the shared value still names it");
        run(&store, Wish::Write(own(None)), &|| true).unwrap();
        assert!(!local.join(BACKGROUNDS).join("land.png").exists());
        assert!(local.join(BACKGROUNDS).join("sea.png").exists());
    }

    #[test]
    fn of_several_quick_choices_the_last_wins_and_no_copy_is_left_over() {
        let place = Place::new("quick");
        let pictures: Vec<_> = (0..6).map(|i| place.picture(&format!("{i}.png"), i)).collect();
        for round in 0..10 {
            for path in &pictures {
                change(place.store.clone(), Wish::Keep(path.clone()), |result| result.unwrap());
                std::thread::sleep(Duration::from_millis(round));
            }
            flush();
            assert_eq!(place.kept(), [place.setting()], "round {round}");
            assert!(place.setting().starts_with('5'), "round {round}: {}", place.setting());
        }
        change(place.store.clone(), Wish::Keep(pictures[0].clone()), |_| ());
        change(place.store.clone(), Wish::Write(value("\"\"")), |result| result.unwrap());
        flush();
        assert_eq!((place.setting().as_str(), place.kept()), ("", vec![]));
        // Found out only after the copy was made.
        run(&place.store, Wish::Keep(pictures[0].clone()), &|| false).unwrap();
        assert_eq!((place.setting().as_str(), place.kept()), ("", vec![]));
    }
}
