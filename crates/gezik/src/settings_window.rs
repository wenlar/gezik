//! Settings… (spec 14 §4): settings.toml's single settings in a window of their own. The rows
//! come from `gezik_config::schema`: descriptions and defaults from the template, values from the
//! file's text as last read (the UI thread reads no file). A change is written at once through
//! the settings writer's queue; the reload that follows updates every window and this one.
//! The window is made when it opens and let go when it closes: nothing of it stays.

mod backup;
mod shortcuts;
mod themes;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gezik_config::schema::{self, Described, FIELDS, Field, Kind, Page};
use gezik_config::settings::Settings;
use gezik_config::settings_writer::SettingsChange;
use gezik_config::shortcuts::Platform;
use gezik_config::store::{ConfigFiles, ConfigStore};
use gezik_config::theme::{BUILTIN_THEMES, ResolvedTheme};
use gezik_core::nav::Location;
use gezik_i18n::{t, tn, tx};
use gezik_platform::choose_picture::Chosen;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::background::Wish;
use crate::settings_backup::Folders;
use crate::{SettingItem, SettingsWindow, Theme};
use shortcuts::Pressed;

/// Slint's modifier keys: pressed alone, a shortcut waits for the rest.
const MODIFIERS: [slint::platform::Key; 9] = {
    use slint::platform::Key as K;
    [K::Shift, K::ShiftR, K::Control, K::ControlR, K::Alt, K::AltGr, K::Meta, K::MetaR, K::CapsLock]
};

/// The row menu's items (spec 14 §10.3).
const RESET: i32 = 2810;
const COPY_KEY: i32 = 2811;
const EDIT_FILE: i32 = 2812;
/// Only on This Computer, or (a value there) Use the Shared Value (spec 14 §8.2).
const THIS_COMPUTER: i32 = 2813;

/// What the window shows of settings.toml.
#[derive(Default)]
struct Shown {
    described: Vec<Described>,
    /// Each field's value in the file (`None`: the default).
    values: Vec<Option<String>>,
    /// With a sync folder: each field's value in settings.local.toml (it wins).
    local_values: Vec<Option<String>>,
    /// The syntax error that makes the rows read-only.
    broken: Option<String>,
    unknown: usize,
    /// The themes folder's ids.
    themes: Vec<String>,
    /// The language row's choices (`language::options`).
    languages: Vec<String>,
    page: usize,
    query: String,
    /// The fields of the rows, in order.
    rows: Vec<usize>,
    /// The Keyboard page's shortcuts (`shortcuts::rows`), and those shown after the fields.
    keys: Vec<shortcuts::KeyRow>,
    key_rows: Vec<usize>,
    /// settings.toml's text (the shortcut conflicts read `[shortcuts]` from it).
    text: String,
    /// The changes a shortcut's Replace? writes, for that key row.
    pending: Option<(usize, Vec<SettingsChange>)>,
    /// Themes from GitHub, and those of their rows shown (after the key rows).
    got: themes::Themes,
    theme_rows: Vec<themes::Row>,
    /// Export, import and the backups, and those of their rows shown (after the theme rows).
    backup: backup::Backup,
    backup_rows: Vec<backup::Row>,
}

impl Shown {
    fn read(&mut self, files: &ConfigFiles, settings: &Settings) {
        let text = files.settings.as_deref().unwrap_or(gezik_config::store::SETTINGS_TEMPLATE);
        text.clone_into(&mut self.text);
        self.keys = shortcuts::rows(settings, Platform::current());
        match schema::values(text) {
            Ok(values) => (self.values, self.broken) = (values, None),
            Err(warning) => {
                // Read-only, with the values of the last text that read (what was in effect
                // before the file broke), not the built-in defaults.
                let last = LAST_GOOD.with(|l| l.borrow().as_deref().and_then(|text| schema::values(text).ok()));
                self.values = last.unwrap_or_else(|| vec![None; FIELDS.len()]);
                self.broken = Some(warning.to_string());
            }
        }
        self.unknown = schema::unknown_keys(text);
        self.local_values = files.local_settings.as_deref().and_then(|t| schema::values(t).ok()).unwrap_or_default();
        let store = crate::windows::config();
        let backup = &mut self.backup;
        backup.synced = store.as_ref().filter(|s| s.is_synced()).map(ConfigStore::shared_dir);
        backup.unsaved = store.map_or(0, |s| s.unsaved());
        backup.offline = files.offline;
        backup.cloud = crate::windows::config().is_some_and(|s| crate::cloud_sync::on(&s));
        let server = FIELDS.iter().position(|f| f.path() == "cloud-sync.server").and_then(|i| self.values.get(i));
        backup.server = server.cloned().flatten().unwrap_or_else(|| crate::cloud_sync::SERVER.to_owned());
        files.conflicts.clone_into(&mut backup.conflicts);
        if backup.review.as_ref().is_some_and(|r| !backup.conflicts.contains(&r.copy)) {
            backup.review = None;
        }
        let mut themes: Vec<String> =
            files.themes.keys().filter(|id| !BUILTIN_THEMES.contains(&id.as_str())).cloned().collect();
        themes.sort();
        self.themes = themes;
        self.languages = crate::language::options(files);
        self.got.read(&files.themes);
    }

    /// The fields shown: the page's, or with a search every page's that it finds.
    fn pick_rows(&mut self) {
        let page = Page::ALL[self.page.min(Page::ALL.len() - 1)];
        let query = self.query.trim();
        self.rows = FIELDS
            .iter()
            .enumerate()
            .filter(|(i, field)| match query {
                "" => field.page == page,
                query => schema::matches(field, &self.described[*i], query),
            })
            .map(|(i, _)| i)
            .collect();
        // No search: the Keyboard page's (an empty query matches every row).
        self.key_rows = match query {
            "" if page != Page::Keyboard => Vec::new(),
            _ => (0..self.keys.len()).filter(|&k| shortcuts::matches(&self.keys[k], query)).collect(),
        };
        self.theme_rows = match query {
            "" if page != Page::Appearance => Vec::new(),
            _ => self.got.rows(query),
        };
        self.backup_rows = match query {
            "" if page == Page::General => vec![backup::Row::Updates],
            "" if page != Page::SyncAndBackup => Vec::new(),
            _ => self.backup.rows(query),
        };
    }

    /// The rows that edit settings.toml (read-only while it does not read): the fields and keys.
    fn locked_rows(&self) -> usize {
        self.rows.len() + self.key_rows.len()
    }

    /// Why settings.toml cannot be changed now: it does not read, or the sync folder is away
    /// (marked with `tx!`, translated where shown).
    fn locked(&self) -> Option<&'static str> {
        if self.broken.is_some() {
            Some(tx!("Fix settings.toml first"))
        } else if self.backup.offline {
            Some(tx!("The settings folder is not available: read-only until it is back"))
        } else {
            None
        }
    }

    /// Field `i`'s value in effect: this computer's, else settings.toml's (`None`: the default).
    fn value(&self, i: usize) -> Option<&str> {
        self.local_values.get(i).and_then(Option::as_deref).or(self.values[i].as_deref())
    }

    /// Only on This Computer for row `row`'s field, or Use the Shared Value when it is one.
    fn this_computer(&self, row: usize) -> Result<SettingsChange, &'static str> {
        let i = *self.rows.get(row).ok_or("")?;
        if let Some(why) = self.locked() {
            return Err(why);
        }
        let field = &FIELDS[i];
        let (table, key) = (field.table.map(str::to_owned), field.key.to_owned());
        if self.local_values.get(i).is_some_and(Option::is_some) {
            return Ok(SettingsChange::Local { table, key, value: None });
        }
        if matches!(field.kind, Kind::List | Kind::Integration) {
            return Err(tx!("Change it in settings.local.toml"));
        }
        let value = match &self.values[i] {
            Some(shown) => schema::literal(field.kind, shown),
            None => self.described[i].literal.clone(),
        };
        Ok(SettingsChange::Local { table, key, value: Some(value.ok_or(tx!("Change it in settings.local.toml"))?) })
    }

    /// The window row of backup row `row`, if shown.
    fn backup_index(&self, row: backup::Row) -> Option<usize> {
        let at = self.backup_rows.iter().position(|r| *r == row)?;
        Some(self.locked_rows() + self.theme_rows.len() + at)
    }

    /// The backup row of window row `row` (they come after the theme rows).
    fn backup_of(&self, row: usize) -> Option<backup::Row> {
        self.backup_rows.get(row.checked_sub(self.locked_rows() + self.theme_rows.len())?).copied()
    }

    /// The theme row of window row `row` (they come after the key rows).
    fn theme_of(&self, row: usize) -> Option<themes::Row> {
        self.theme_rows.get(row.checked_sub(self.rows.len() + self.key_rows.len())?).copied()
    }

    /// The key row of window row `row` (they come after the fields), as an index in `keys`.
    fn key_of(&self, row: usize) -> Option<usize> {
        self.key_rows.get(row.checked_sub(self.rows.len())?).copied()
    }

    fn item(&self, i: usize) -> SettingItem {
        let field = &FIELDS[i];
        let described = &self.described[i];
        let options: Vec<SharedString> = match field.kind {
            Kind::Choice(options) => options.iter().map(|o| choice_label(field, o, &[]).as_ref().into()).collect(),
            Kind::Theme => {
                let auto = (field.key == "theme").then_some("auto");
                auto.into_iter()
                    .chain(BUILTIN_THEMES)
                    .map(|id| choice_label(field, id, &[]).as_ref().into())
                    .chain(self.themes.iter().map(SharedString::from))
                    .collect()
            }
            Kind::Language => self.languages.iter().map(SharedString::from).collect(),
            Kind::Percent(low, high) => [low, high].map(|n| SharedString::from(n.to_string())).to_vec(),
            _ => Vec::new(),
        };
        SettingItem {
            kind: match field.kind {
                Kind::Bool => 0,
                Kind::Choice(_) | Kind::Theme | Kind::Language => 1,
                Kind::Int | Kind::Text | Kind::Path => 2,
                Kind::List => 3,
                Kind::Integration => 4,
                Kind::Percent(..) => 8,
            },
            title: t(&field.context(), &field.title()).as_ref().into(),
            key: field.path().into(),
            // The bundled font has no ▸ (the template's "Group by ▸ Type").
            description: t(&field.context(), &described.description).replace('▸', ">").into(),
            value: choice_label(field, self.value(i).unwrap_or(&described.default), &self.languages).as_ref().into(),
            is_default: self.value(i).is_none(),
            default: choice_label(field, &described.default, &self.languages).as_ref().into(),
            options: ModelRc::new(VecModel::from(options)),
            place: match (&self.backup.synced, self.local_values.get(i).is_some_and(Option::is_some)) {
                (None, _) => 0,
                (Some(_), false) => 1,
                (Some(_), true) => 2,
            },
            browse: field.key == PICTURE,
        }
    }

    /// What the status line says, and whether it is a problem: settings.toml's error, a search
    /// that finds nothing, the unknown keys on the Advanced page.
    fn status(&self) -> (String, bool) {
        if let Some(broken) = &self.broken {
            return (t!("{} — fix it in settings.toml; until then these are read-only", broken), true);
        }
        if self.backup.offline {
            return (t("", gezik_config::sync_folder::OFFLINE_NOTE).into_owned(), true);
        }
        if self.locked_rows() + self.theme_rows.len() + self.backup_rows.len() == 0 {
            return (t!("No setting matches").into_owned(), false);
        }
        let advanced = Page::ALL[self.page.min(Page::ALL.len() - 1)] == Page::Advanced && self.query.trim().is_empty();
        let text = match self.unknown {
            n if !advanced || n == 0 => t!("Type in the box above to search every page").into_owned(),
            n => tn!(
                "{n} key Gezik does not know is in settings.toml (it stays there; see the notice)"
                    | "{n} keys Gezik does not know are in settings.toml (they stay there; see the notice)",
                n
            ),
        };
        (text, false)
    }

    /// The change `input` makes to row `row`'s field, or why it makes none.
    fn change_field(&self, i: usize, input: &str) -> Result<Option<SettingsChange>, String> {
        if let Some(why) = self.locked() {
            return Err(t("", why).into_owned());
        }
        let field = &FIELDS[i];
        // A language's choice says its name after the code; another choice is shown translated.
        let input = match field.kind {
            Kind::Language => crate::language::code_of(input),
            Kind::Choice(options) => {
                options.iter().find(|o| choice_label(field, o, &[]) == input.trim()).map_or(input, |o| *o)
            }
            // A user's theme shows as it is named; it wins over a built-in's label.
            Kind::Theme if !self.themes.iter().any(|id| id == input.trim()) => {
                let builtin = ["auto"].into_iter().chain(BUILTIN_THEMES);
                builtin.into_iter().find(|id| choice_label(field, id, &[]) == input.trim()).unwrap_or(input)
            }
            _ => input,
        };
        let shown = self.value(i).unwrap_or(&self.described[i].default);
        if input.trim() == shown && self.value(i).is_some() {
            return Ok(None);
        }
        let literal = schema::literal(field.kind, input).ok_or_else(|| match field.kind {
            Kind::Int => t!("Type a whole number").into_owned(),
            _ => t!("Not one of the choices").into_owned(),
        })?;
        schema::check(field, &literal)?;
        Ok(Some(value_change(field, Some(literal))))
    }
}

/// The built-in themes' names as the theme rows show them (a user's theme keeps its name).
const THEME_LABELS: [&str; 5] = [
    tx!("choice:theme" => "auto"),
    tx!("choice:theme" => "light"),
    tx!("choice:theme" => "dark"),
    tx!("choice:theme" => "classic-light"),
    tx!("choice:theme" => "classic-dark"),
];

/// A choice as the row shows it (spec 15 §6): translated; the value written stays as it is.
/// A language shows its name from `languages` (the row's choices, `tr — Türkçe`).
fn choice_label<'a>(field: &Field, value: &'a str, languages: &'a [String]) -> std::borrow::Cow<'a, str> {
    match field.kind {
        Kind::Choice(_) => t(&field.choice_context(), value),
        Kind::Theme if THEME_LABELS.contains(&value) => t("choice:theme", value),
        Kind::Language => languages
            .iter()
            .find(|o| crate::language::code_of(o).eq_ignore_ascii_case(value.trim()))
            .and_then(|o| o.split(" — ").nth(1))
            .unwrap_or(value)
            .into(),
        Kind::Integration => match value {
            "true" => t!("On"),
            "false" => t!("Off"),
            _ => value.into(),
        },
        _ => value.into(),
    }
}

fn value_change(field: &Field, literal: Option<String>) -> SettingsChange {
    SettingsChange::Value { table: field.table.map(str::to_owned), key: field.key.to_owned(), value: literal }
}

/// The one path with a Browse… button.
const PICTURE: &str = crate::background::KEY;

/// What Browse… hands the dialog, for its answer.
type ChosenPicture = Box<dyn FnOnce(Chosen) + Send>;

struct Open {
    window: SettingsWindow,
    shown: RefCell<Shown>,
    rows: Rc<VecModel<SettingItem>>,
    /// Counts the theme previews: a revert waits and goes only if no newer one came.
    previews: Cell<u64>,
    /// The status the rows last asked for (to tell it from an outcome said since).
    auto_status: RefCell<String>,
    /// The open file dialog of Browse… and its number. It closes when this goes.
    choosing: RefCell<Option<(u64, Box<dyn Any>)>>,
    /// The picture path typed last, while it is copied: Enter and then leaving the field is one
    /// choice.
    typed: RefCell<String>,
}

thread_local! {
    static OPEN: RefCell<Option<Rc<Open>>> = const { RefCell::new(None) };
    /// settings.toml's last text that read, for the rows while the file is broken.
    static LAST_GOOD: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The config files are about to be replaced by a fresh read: their settings.toml text is kept
/// if it reads (the rows show it while the new one is broken). Only on a reload, never idle.
pub fn keep_last_good(files: &ConfigFiles) {
    let Some(text) = files.settings.as_deref() else { return };
    if schema::values(text).is_ok() {
        LAST_GOOD.with(|l| *l.borrow_mut() = Some(text.to_owned()));
    }
}

fn current() -> Option<Rc<Open>> {
    OPEN.with(|o| o.borrow().clone())
}

/// Opens the window, or brings it forward when it is open.
pub fn open() {
    if let Some(open) = current() {
        let _ = open.window.show();
        crate::single_instance::raise_native(open.window.window());
        #[cfg(target_os = "macos")]
        gezik_platform::app::activate();
        return;
    }
    let window = match SettingsWindow::new() {
        Ok(window) => window,
        Err(err) => return note(t!("Cannot open Settings: {}", err)),
    };
    if let Some(theme) = crate::theme_bridge::current() {
        crate::theme_bridge::apply_global(&window.global::<Theme>(), &theme);
    }
    // Where the shortcuts get the key being pressed (keys.rs `Press`), as the main windows do.
    window.window().on_winit_window_event(|_, event| {
        match event {
            winit::event::WindowEvent::KeyboardInput { event, .. } => crate::keys::note_key(event),
            winit::event::WindowEvent::Focused(false) => crate::keys::forget_altgr(),
            _ => {}
        }
        EventResult::Propagate
    });
    let mut shown = Shown { described: schema::describe(gezik_config::store::SETTINGS_TEMPLATE), ..Shown::default() };
    with_settings(|settings| match crate::windows::files() {
        Some(files) => shown.read(&gezik_config::lock(&files), settings),
        None => shown.read(&ConfigFiles::default(), settings),
    });
    let date = gezik_platform::local_date_parts(std::time::SystemTime::now())
        .map(|p| format!("{:04}-{:02}-{:02}", p.year, p.month, p.day))
        .unwrap_or_default();
    let zip = gezik_config::paths::KnownDirs::system().expand(&format!("{{documents}}/gezik-settings-{date}.zip"));
    shown.backup.export_to = zip.display().to_string();
    shown.backup.suggest = crate::cloud::first_root();
    shown.pick_rows();
    set_pages(&window);
    let open = Rc::new(Open {
        window,
        shown: RefCell::new(shown),
        rows: Rc::new(VecModel::default()),
        previews: Cell::new(0),
        auto_status: RefCell::default(),
        choosing: RefCell::default(),
        typed: RefCell::default(),
    });
    open.window.set_rows(ModelRc::from(open.rows.clone()));
    show_rows(&open, true);
    bind(&open);
    OPEN.with(|o| *o.borrow_mut() = Some(open.clone()));
    if let Err(err) = open.window.show() {
        close();
        note(t!("Cannot open Settings: {}", err));
    }
}

/// Opens the window at its Keyboard page (`edit-shortcuts`).
pub fn open_shortcuts() {
    open_at(Page::Keyboard);
}

/// Opens the window at its Appearance page, where Get Theme is (`install-theme`).
pub fn open_themes() {
    if let Some(open) = open_at(Page::Appearance) {
        say(&open, &t!("Paste the address in Get Theme and press Enter"));
        let get = open.shown.borrow().theme_rows.iter().position(|r| *r == themes::Row::Get);
        let before = open.shown.borrow().locked_rows();
        if let Some(get) = get {
            focus_row(&open, before + get);
        }
    }
}

/// Opens the window at its Sync and Backup page (`export-settings`, `import-settings`).
pub fn open_backup(import: bool) {
    if let Some(open) = open_at(Page::SyncAndBackup) {
        let said = if import {
            t!("Type the zip's path in Import Settings and press Enter")
        } else {
            t!("Type the zip's path in Export Settings and press Enter")
        };
        say(&open, &said);
        let wanted = if import { backup::Row::Import } else { backup::Row::Export };
        let at = open.shown.borrow().backup_index(wanted);
        if let Some(at) = at {
            focus_row(&open, at);
        }
    }
}

/// Scrolls row `row` into view and gives its control the keyboard (once the rows are laid out).
fn focus_row(open: &Open, row: usize) {
    open.window.set_focus_row(-1);
    let row = i32::try_from(row).unwrap_or(-1);
    // After a frame, not on the next turn: the -1 must be seen (the same row asked for again
    // is a change then), and a row just added must exist and be laid out.
    slint::Timer::single_shot(Duration::from_millis(50), move || {
        if let Some(open) = current() {
            open.window.set_focus_row(row);
        }
    });
}

fn open_at(page: Page) -> Option<Rc<Open>> {
    open();
    let open = current()?;
    open.shown.borrow_mut().page = Page::ALL.iter().position(|p| *p == page).unwrap_or(0);
    open.shown.borrow_mut().pick_rows();
    show_rows(&open, true);
    Some(open)
}

/// `f` with the settings in effect (their shortcuts and commands).
fn with_settings<R>(f: impl FnOnce(&Settings) -> R) -> R {
    match crate::windows::loaded() {
        Some(loaded) => f(&loaded.settings),
        None => f(&Settings::default()),
    }
}

/// Lets the window go (its close button, the end of main).
pub fn close() {
    let Some(open) = OPEN.with(|o| o.borrow_mut().take()) else { return };
    // Before the window it belongs to.
    open.choosing.take();
    let _ = open.window.hide();
    themes::stop();
    end_preview_now();
}

/// The pages and the two links after them, in the language in use.
fn set_pages(window: &SettingsWindow) {
    let links = [tx!("Open settings.toml"), tx!("Open Config Folder")];
    let pages: Vec<SharedString> =
        Page::ALL.iter().map(|p| p.title()).chain(links).map(|title| t("", title).as_ref().into()).collect();
    window.set_pages(ModelRc::new(VecModel::from(pages)));
}

/// The config files were read again (settings.toml, a theme or a language changed): the rows
/// follow.
pub fn refresh(files: &ConfigFiles) {
    let Some(open) = current() else { return };
    set_pages(&open.window);
    open.typed.take();
    with_settings(|settings| open.shown.borrow_mut().read(files, settings));
    open.shown.borrow_mut().pick_rows();
    show_rows(&open, false);
}

/// An update check or a cloud sync round started or ended: the Updates and Cloud Sync rows follow.
pub fn refresh_updates() {
    if let Some(open) = current() {
        show_rows(&open, false);
    }
}

/// The theme shown changed: this window too.
pub fn retheme(theme: &ResolvedTheme) {
    if let Some(open) = current() {
        crate::theme_bridge::apply_global(&open.window.global::<Theme>(), theme);
    }
}

/// Puts the rows in the window: all new (a page or a search) or row by row, so a field being
/// typed in keeps its text and the keyboard (rows that come or go are added or taken at the end).
fn show_rows(open: &Open, new: bool) {
    // What waits for the sync folder changes without a reload (a pin made meanwhile).
    let unsaved = crate::windows::config().map_or(0, |store| store.unsaved());
    open.shown.borrow_mut().backup.unsaved = unsaved;
    if unsaved == 0 && gezik_config::settings_writer::says_kept(open.window.get_status().as_str()) {
        say(open, "");
    }
    let shown = open.shown.borrow();
    let keys = shown.key_rows.iter().map(|&k| shortcuts::item(&shown.keys[k], Platform::current()));
    let found = shown.theme_rows.iter().map(|&row| shown.got.item(row));
    let backups = shown.backup_rows.iter().map(|&row| shown.backup.item(row));
    let items: Vec<SettingItem> =
        shown.rows.iter().map(|&i| shown.item(i)).chain(keys).chain(found).chain(backups).collect();
    if new {
        open.rows.set_vec(items);
    } else {
        let count = items.len();
        for (row, item) in items.into_iter().enumerate() {
            match open.rows.row_data(row) {
                None => open.rows.push(item),
                Some(old) if !same(&old, &item) => open.rows.set_row_data(row, item),
                Some(_) => {}
            }
        }
        while open.rows.row_count() > count {
            open.rows.remove(open.rows.row_count() - 1);
        }
    }
    open.window.set_page(i32::try_from(shown.page).unwrap_or(0));
    open.window.set_read_only(shown.locked().is_some());
    open.window.set_locked_rows(i32::try_from(shown.locked_rows()).unwrap_or(i32::MAX));
    let (status, bad) = shown.status();
    let list = shown.backup_rows.contains(&backup::Row::Restore) && shown.backup.backups.is_none();
    drop(shown);
    // A reload keeps what the status line says (an import's outcome) unless it is a new
    // problem; the rows' own earlier status (a problem now fixed) is replaced.
    let before = open.auto_status.replace(status.clone());
    let ours = open.window.get_status().as_str() == before;
    if new || ours || (bad && status != before) {
        open.window.set_status(status.into());
        open.window.set_status_bad(bad);
    }
    if list {
        list_backups(open);
    }
}

/// Whether two rows show the same (their choices are new models each time).
fn same(a: &SettingItem, b: &SettingItem) -> bool {
    (a.kind, &a.title, &a.key, &a.value, a.is_default, &a.default, &a.description, a.place)
        == (b.kind, &b.title, &b.key, &b.value, b.is_default, &b.default, &b.description, b.place)
        && a.options.iter().eq(b.options.iter())
}

fn bind(open: &Rc<Open>) {
    let window = &open.window;
    let weak = Rc::downgrade(open);
    let field_of =
        |open: &Open, row: i32| -> Option<usize> { open.shown.borrow().rows.get(usize::try_from(row).ok()?).copied() };
    let rows_from = |weak: &std::rc::Weak<Open>, change: &dyn Fn(&mut Shown)| {
        if let Some(open) = weak.upgrade() {
            change(&mut open.shown.borrow_mut());
            open.shown.borrow_mut().pick_rows();
            show_rows(&open, true);
        }
    };
    window.on_page_chosen({
        let weak = weak.clone();
        move |page| match usize::try_from(page).unwrap_or(0).checked_sub(Page::ALL.len()) {
            None => rows_from(&weak, &|shown| shown.page = usize::try_from(page).unwrap_or(0)),
            Some(0) => edit_file(),
            Some(_) => open_folder(),
        }
    });
    window.on_search({
        let weak = weak.clone();
        move |text| rows_from(&weak, &|shown| shown.query = text.to_string())
    });
    window.on_commit({
        let weak = weak.clone();
        move |row, text| {
            let Some(open) = weak.upgrade() else { return };
            let row = usize::try_from(row).unwrap_or(usize::MAX);
            let theme_row = open.shown.borrow().theme_of(row);
            if let Some(theme_row) = theme_row {
                return theme_chosen(&open, theme_row, &text);
            }
            let backup_row = open.shown.borrow().backup_of(row);
            if let Some(backup_row) = backup_row {
                return backup_chosen(&open, backup_row, &text);
            }
            // A shortcut's Replace? answered.
            // Bound first: the borrow must end before `pending` is taken below.
            let key = open.shown.borrow().key_of(row);
            if let Some(key) = key {
                let pending = open.shown.borrow_mut().pending.take();
                say(&open, "");
                if let Some((_, changes)) = pending.filter(|(of, _)| *of == key && text == t!("Replace")) {
                    changes.into_iter().for_each(write);
                }
                return;
            }
            let field = open.shown.borrow().rows.get(row).copied();
            if let Some(field) = field {
                commit(&open, field, &text);
            }
        }
    });
    window.on_key({
        let weak = weak.clone();
        move |row, text, control, alt, shift, meta| {
            let Some(open) = weak.upgrade() else { return 1 };
            let key = open.shown.borrow().key_of(usize::try_from(row).unwrap_or(usize::MAX));
            let Some(key) = key else { return 1 };
            let locked = open.shown.borrow().locked();
            if let Some(why) = locked {
                say_bad(&open, &t("", why));
                return 1;
            }
            // As the main windows read a key (windows.rs `on_key_event`).
            let press = crate::keys::take_pressed();
            let (control, alt) = press.modifiers(control, alt);
            let text = crate::keys::shortcut_text(&text, control);
            let platform = Platform::current();
            let chord = crate::keys::chord_from_press(&text, press.physical, control, alt, shift, meta, platform);
            let modifier = MODIFIERS.iter().any(|m| text.chars().eq([char::from(*m)]));
            let outcome = with_settings(|settings| {
                let shown = open.shown.borrow();
                shortcuts::pressed(&shown.keys[key], chord, modifier, settings, &shown.text, platform)
            });
            match outcome {
                Pressed::Wait(why) => {
                    if !why.is_empty() {
                        say_bad(&open, &why);
                    }
                    0
                }
                Pressed::Done(word) => {
                    say(&open, &word);
                    1
                }
                Pressed::Write(changes) => {
                    say(&open, "");
                    changes.into_iter().for_each(write);
                    1
                }
                Pressed::Ask(question, changes) => {
                    open.shown.borrow_mut().pending = Some((key, changes));
                    say(&open, &question);
                    2
                }
            }
        }
    });
    window.on_hovered({
        let weak = weak.clone();
        move |row, option| {
            let Some(open) = weak.upgrade() else { return };
            if field_of(&open, row).is_some_and(|i| FIELDS[i].kind == Kind::Theme) {
                drop(open);
                preview(&option);
                return;
            }
            let theme_row = open.shown.borrow().theme_of(usize::try_from(row).unwrap_or(usize::MAX));
            let shown = theme_row.and_then(|row| open.shown.borrow().got.preview(row));
            drop(open);
            match shown {
                Some((id, text)) if !option.is_empty() => preview_theme(&id, text.as_deref()),
                Some(_) => preview(""),
                None => {}
            }
        }
    });
    window.on_button({
        let weak = weak.clone();
        move |row| {
            let Some(open) = weak.upgrade() else { return };
            match field_of(&open, row).map(|i| FIELDS[i].kind) {
                Some(Kind::Integration) => {
                    crate::windows::with_focused(|_| {
                        crate::integration::with_current(crate::integration::Integration::open)
                    });
                }
                Some(Kind::Path) => browse(&open, |folders, done| {
                    let window = open.window.window().window_handle();
                    Ok(Box::new(gezik_platform::choose_picture::open(&window, folders, done)?))
                }),
                Some(_) => edit_file(),
                None => {}
            }
        }
    });
    window.on_row_action({
        let weak = weak.clone();
        move |row, id| {
            let Some(open) = weak.upgrade() else { return 1 };
            // A theme or backup row: its key is what Copy Key copies.
            if usize::try_from(row).is_ok_and(|row| row >= open.shown.borrow().locked_rows()) {
                let key = usize::try_from(row).ok().and_then(|row| open.rows.row_data(row)).map(|i| i.key);
                let key = key.unwrap_or_default();
                match id {
                    COPY_KEY if gezik_platform::clipboard::write_text(&key).is_err() => {
                        say(&open, &t!("Cannot use the clipboard"));
                    }
                    EDIT_FILE => edit_file(),
                    _ => {}
                }
                return 1;
            }
            let key = open.shown.borrow().key_of(usize::try_from(row).unwrap_or(usize::MAX));
            if let Some(index) = key {
                let shown = open.shown.borrow();
                let key = &shown.keys[index];
                match id {
                    RESET if shown.locked().is_some() => say(&open, &t("", shown.locked().unwrap_or_default())),
                    RESET => {
                        let reset = with_settings(|s| shortcuts::reset(key, s, &shown.text, Platform::current()));
                        drop(shown);
                        match reset {
                            Ok(Pressed::Ask(question, changes)) => {
                                open.shown.borrow_mut().pending = Some((index, changes));
                                say(&open, &question);
                                return 2;
                            }
                            Ok(Pressed::Write(changes)) => changes.into_iter().for_each(write),
                            Ok(Pressed::Wait(why) | Pressed::Done(why)) => say(&open, &why),
                            Err(why) => say(&open, &t("", why)),
                        }
                    }
                    COPY_KEY if gezik_platform::clipboard::write_text(&key.path).is_err() => {
                        say(&open, &t!("Cannot use the clipboard"));
                    }
                    EDIT_FILE => edit_file(),
                    _ => {}
                }
                return 1;
            }
            let Some(i) = field_of(&open, row) else { return 1 };
            let field = &FIELDS[i];
            match id {
                RESET if matches!(field.kind, Kind::List | Kind::Integration) => {
                    say(&open, &t!("Change it in settings.toml or System Integration"));
                }
                RESET if open.shown.borrow().locked().is_some() => {
                    say(&open, &t("", open.shown.borrow().locked().unwrap_or_default()));
                }
                RESET => write(value_change(field, open.shown.borrow().described[i].literal.clone())),
                THIS_COMPUTER => {
                    let change = open.shown.borrow().this_computer(usize::try_from(row).unwrap_or(usize::MAX));
                    match change {
                        Ok(change) => {
                            let back = matches!(&change, SettingsChange::Local { value: None, .. });
                            say(
                                &open,
                                &if back { t!("The shared value again") } else { t!("Only on this computer now") },
                            );
                            write(change);
                        }
                        Err(why) => say_bad(&open, &t("", why)),
                    }
                }
                COPY_KEY => {
                    if gezik_platform::clipboard::write_text(&field.path()).is_err() {
                        say(&open, &t!("Cannot use the clipboard"));
                    }
                }
                EDIT_FILE => edit_file(),
                _ => {}
            }
            1
        }
    });
    window.on_escape(|| slint::Timer::single_shot(Duration::ZERO, close));
    window.window().on_close_requested(|| {
        // Not inside the window's own event: on the next turn of the event loop.
        slint::Timer::single_shot(Duration::ZERO, close);
        slint::CloseRequestResponse::HideWindow
    });
}

/// Opens the config folder (settings.toml's) in a new tab of the window last used.
fn open_folder() {
    open_folder_of(ConfigStore::shared_dir);
}

/// Opens one of the store's folders in a new tab of the window last used.
fn open_folder_of(which: fn(&ConfigStore) -> std::path::PathBuf) {
    let Some(dir) = crate::windows::config().map(|store| which(&store)) else { return };
    crate::windows::with_focused(|_| {
        crate::panes::with_active(|p| p.nav.open_tab(Location::Path(dir), true));
    });
}

/// Hands `change` to the writer; a failure shows in the status line.
/// Writes `text` as field `i`'s value, or says why not.
fn commit(open: &Open, i: usize, text: &str) {
    let change = open.shown.borrow().change_field(i, text);
    match change {
        Ok(Some(change)) => {
            let picture = gezik_config::settings::background_text(text);
            if FIELDS[i].key == PICTURE && !picture.is_empty() {
                if open.typed.replace(picture.to_owned()) != picture
                    && let Some(store) = crate::windows::config()
                {
                    say(open, "");
                    keep_picture(Wish::Keep(gezik_config::paths::background_path(picture, store.local_dir())));
                }
                return;
            }
            say(open, "");
            write(change);
        }
        Ok(None) => {}
        Err(why) => {
            let title = t(&FIELDS[i].context(), &FIELDS[i].title()).into_owned();
            // TRANSLATORS: {0} is a setting's title, {1} why its value is refused.
            say_bad(open, &t!("{0}: {1} — not written", title, why));
        }
    }
}

/// Browse…: `choose` opens the system's file dialog in the first of the folders it gets that
/// exists (a picture's used where it is, then Pictures), and hands back what closes the dialog
/// when dropped. One dialog at a time; the window goes on meanwhile.
fn browse(open: &Open, choose: impl FnOnce(Vec<PathBuf>, ChosenPicture) -> Result<Box<dyn Any>, String>) {
    thread_local!(static LAST: Cell<u64> = const { Cell::new(0) });
    if open.choosing.borrow().is_some() {
        return;
    }
    let number = LAST.with(|last| {
        last.set(last.get() + 1);
        last.get()
    });
    let dirs = gezik_config::paths::KnownDirs::system();
    let now = with_settings(|settings| settings.background_picture.clone());
    // Gezik's own copy (a bare name) says nothing about where the user's pictures are.
    let own = gezik_config::paths::is_background_name(&now);
    let near = dirs.expand(&now).parent().filter(|_| !own).map(PathBuf::from);
    let folders = near.into_iter().chain([dirs.expand("{pictures}")]).filter(|folder| folder.is_absolute()).collect();
    let done = Box::new(move |result| {
        let _ = slint::invoke_from_event_loop(move || chosen(number, result));
    });
    match choose(folders, done) {
        Ok(dialog) => *open.choosing.borrow_mut() = Some((number, dialog)),
        Err(why) => say_bad(open, &t!("Cannot open the file chooser: {}", why)),
    }
}

/// Dialog `number` ended: its picture is kept as a typed one is. Nothing if Settings closed since.
fn chosen(number: u64, result: Chosen) {
    let Some(open) = current() else { return };
    let ours = open.choosing.borrow_mut().take_if(|(of, _)| *of == number);
    if ours.is_none() {
        return;
    }
    match result {
        Ok(Some(path)) => {
            let locked = open.shown.borrow().locked();
            match locked {
                Some(why) => say_bad(&open, &t("", why)),
                None => {
                    say(&open, "");
                    keep_picture(Wish::Keep(path));
                }
            }
        }
        Ok(None) => {}
        Err(why) => say_bad(&open, &t!("Cannot open the file chooser: {}", why)),
    }
}

/// Changes the background picture with Gezik's copy of it; a failure shows in the status line,
/// here or (Settings closed meanwhile) in the main window's.
fn keep_picture(wish: Wish) {
    let Some(store) = crate::windows::config() else { return };
    crate::background::change(store, wish, |result| {
        let Err(why) = result else { return };
        let _ = slint::invoke_from_event_loop(move || match current() {
            Some(open) => {
                open.typed.take();
                say_bad(&open, &why);
            }
            None => note(why),
        });
    });
}

fn write(change: SettingsChange) {
    if let SettingsChange::Value { key, .. } | SettingsChange::Local { key, .. } = &change
        && key == PICTURE
    {
        return keep_picture(Wish::Write(change));
    }
    let Some(config) = crate::windows::config() else { return };
    config.write_settings(change, |result| {
        if let Err(warning) = result {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(open) = current() {
                    say_bad(&open, &warning.to_string());
                }
            });
        }
    });
}

fn say(open: &Open, text: &str) {
    open.window.set_status(text.into());
    open.window.set_status_bad(false);
}

fn say_bad(open: &Open, text: &str) {
    open.window.set_status(text.into());
    open.window.set_status_bad(true);
}

/// The status bar of the window last used, when this window cannot show it.
fn note(text: String) {
    crate::windows::with_focused(|_| crate::panes::with_active(|p| p.view.note(text)));
}

/// Opens settings.toml with the system's editor for it.
fn edit_file() {
    let Some(path) = crate::windows::config().map(|store| store.shared_dir().join("settings.toml")) else { return };
    if let Err(err) = open::that_detached(&path) {
        let text = t!("Cannot open {0}: {1}", path.display(), gezik_platform::fs::describe(&err));
        match current() {
            Some(open) => say_bad(&open, &text),
            None => note(text),
        }
    }
}

/// A theme row's choice: Get Theme's address, a theme found's Install, Replace or Keep Both, an
/// installed theme's Use Now, Check for Updates, Open Source Page or Delete Theme.
/// The English option a row's translated choice stands for (the option consts and Cancel);
/// any other text (a typed path, a backup's name, a box's true/false) as it is.
fn source_of(text: &str) -> &str {
    const OPTIONS: [&str; 29] = [
        themes::USE_NOW,
        themes::CHECK,
        themes::SOURCE_PAGE,
        themes::DELETE,
        themes::INSTALL,
        themes::REPLACE,
        themes::KEEP_BOTH,
        backup::IMPORT,
        backup::UNDO,
        backup::OPEN_DATA,
        backup::OPEN_SYNC,
        backup::CHECK_AGAIN,
        backup::STOP,
        backup::USE,
        backup::REPLACE,
        backup::REVIEW,
        backup::THIS_COPY,
        backup::OTHER_COPY,
        backup::MERGE,
        backup::CANCEL,
        backup::START_CLOUD,
        backup::JOIN_CLOUD,
        backup::SYNC_NOW,
        backup::SHOW_CODE,
        backup::STOP_CLOUD,
        backup::DELETE_CLOUD,
        backup::START_AGAIN,
        backup::COPY_CODE,
        backup::DELETE,
    ];
    for option in OPTIONS {
        if t("", option) == text {
            return option;
        }
    }
    text
}

fn theme_chosen(open: &Open, row: themes::Row, text: &str) {
    let text = source_of(text);
    match row {
        themes::Row::Get => fetch(open, text.trim()),
        themes::Row::Found(i) => {
            let date = gezik_platform::local_date_parts(std::time::SystemTime::now())
                .map(|p| format!("{:04}-{:02}-{:02}", p.year, p.month, p.day))
                .unwrap_or_default();
            let shown = open.shown.borrow();
            let Some((id, contents)) = shown.got.install(i, text == themes::KEEP_BOTH, &date) else { return };
            let name = shown.got.found[i].name.clone();
            drop(shown);
            let Some(dir) = crate::windows::config().map(|store| store.shared_dir().join("themes")) else { return };
            say(open, &t!("Installing {}…", name));
            // Off the UI thread; the config watcher's reload then shows it installed.
            std::thread::spawn(move || {
                let written = std::fs::create_dir_all(&dir)
                    .and_then(|()| gezik_config::paths::write_atomic(&themes::theme_path(&dir, &id), &contents));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(open) = current() else { return };
                    match written {
                        Ok(()) => {
                            let mut themes = open.shown.borrow().got.files.clone();
                            themes.insert(id.clone(), contents);
                            open.shown.borrow_mut().got.read(&themes);
                            open.shown.borrow_mut().pick_rows();
                            show_rows(&open, false);
                            say(
                                &open,
                                &t!("Installed {0} as {1}: Use Now is in its row", name, format!("themes/{id}.toml")),
                            );
                        }
                        Err(err) => say_bad(
                            &open,
                            &t!(
                                "Cannot write {0}: {1}",
                                format!("themes/{id}.toml"),
                                gezik_platform::fs::describe(&err)
                            ),
                        ),
                    }
                });
            });
        }
        themes::Row::Installed(i) => {
            let shown = open.shown.borrow();
            let Some(theme) = shown.got.installed.get(i) else { return };
            let (id, address) = (theme.id.clone(), theme.address.clone());
            drop(shown);
            match text {
                themes::USE_NOW => write(SettingsChange::Value {
                    table: None,
                    key: "theme".to_owned(),
                    value: schema::literal(Kind::Theme, &id),
                }),
                themes::CHECK => fetch(open, &address),
                themes::SOURCE_PAGE => match themes::source_page(&address) {
                    Some(url) if open::that_detached(&url).is_ok() => {}
                    _ => say_bad(open, &t!("Cannot open {}", address)),
                },
                themes::DELETE => {
                    let Some(dir) = crate::windows::config().map(|s| s.shared_dir().join("themes")) else { return };
                    // The real file name is read off the UI thread.
                    std::thread::spawn(move || {
                        let path = themes::theme_path(&dir, &id);
                        let _ = slint::invoke_from_event_loop(move || {
                            crate::windows::with_focused(|window| {
                                // Its question (confirm trash) is the main window's: it comes in
                                // front of Settings, not behind it (macOS checklist R46).
                                crate::single_instance::raise(window);
                                crate::operations::with_current(|ops| ops.trash_paths(vec![path], false));
                            });
                        });
                    });
                }
                _ => {}
            }
        }
    }
}

/// Downloads `address` and lists its themes ("": stops the download and clears the list).
fn fetch(open: &Open, address: &str) {
    let fetch = match address {
        "" => None,
        address => match gezik_config::theme_source::resolve(address) {
            Ok(fetch) => Some(fetch),
            Err(why) => return say_bad(open, &t("", why)),
        },
    };
    themes::stop();
    {
        let mut shown = open.shown.borrow_mut();
        shown.got.address = address.to_owned();
        shown.got.found.clear();
        shown.pick_rows();
    }
    show_rows(open, false);
    let Some(fetch) = fetch else { return };
    say(open, &t!("Downloading {}…", fetch.url));
    themes::start(
        fetch,
        |bytes| {
            if let Some(open) = current() {
                say(&open, &t!("Downloading… {} KB", bytes >> 10));
            }
        },
        |result| {
            let Some(open) = current() else { return };
            match result {
                Ok(found) => {
                    let count = found.len();
                    open.shown.borrow_mut().got.found = found;
                    open.shown.borrow_mut().pick_rows();
                    show_rows(&open, false);
                    say(
                        &open,
                        &tn!(
                            "{n} found: point at a choice in a row to preview the theme"
                                | "{n} found: point at a choice in a row to preview the theme",
                            count
                        ),
                    );
                }
                Err(why) => say_bad(&open, &why),
            }
        },
    );
}

/// A Sync and Backup row's change: an export's or import's path, a box, Import or Cancel, a
/// backup to restore, Undo.
fn backup_chosen(open: &Open, row: backup::Row, text: &str) {
    let text = source_of(text);
    use backup::Row;
    use gezik_config::bundle::Group;
    let path = || gezik_config::paths::KnownDirs::system().expand(text.trim().trim_matches('"'));
    let on = text == "true";
    let mut shown = open.shown.borrow_mut();
    let state = &mut shown.backup;
    match row {
        Row::Updates => {
            drop(shown);
            if text == backup::CHECK_NOW {
                crate::update::check_now();
            }
            return show_rows(open, false);
        }
        Row::Portable => {
            if text == backup::OPEN_DATA {
                drop(shown);
                return open_folder_of(|store| store.local_dir().to_owned());
            }
        }
        Row::Sync | Row::Existing | Row::Conflict(_) | Row::Difference(_) | Row::Merge => {
            drop(shown);
            return sync_chosen(open, row, text);
        }
        Row::Cloud | Row::CloudJoin | Row::CloudCode | Row::CloudDelete => {
            drop(shown);
            return cloud_chosen(open, row, text);
        }
        Row::Templates => state.without_templates = !on,
        Row::Views => state.with_views = on,
        Row::Group(group) => {
            state.skipped.retain(|g| *g != group);
            if !on {
                state.skipped.push(group);
            }
        }
        Row::Programs => {}
        Row::Export => {
            text.trim().clone_into(&mut state.export_to);
            if text.trim().is_empty() {
                return;
            }
            let (out, groups) = (path(), state.export_groups());
            drop(shown);
            if groups.contains(&Group::Views) {
                flush_views();
            }
            let saying = t!("Exporting to {}…", out.display());
            let job = move |store: &ConfigStore| {
                store.flush_settings();
                store.flush_views();
                crate::settings_backup::export(&Folders::of(store), &out, &groups).map(|n| (n, out))
            };
            return work(open, &saying, job, |open, result| match (open, result) {
                (Some(open), Ok((n, out))) => {
                    say(open, &tn!("Exported {n} file to {}" | "Exported {n} files to {}", n, out.display()))
                }
                (Some(open), Err(why)) => say_bad(open, &why),
                (None, _) => {}
            });
        }
        Row::Import | Row::Restore => {
            let from = match row {
                Row::Import => path(),
                _ => match crate::windows::config() {
                    Some(store) => store.local_dir().join("backups").join(text),
                    None => return,
                },
            };
            state.import_from = if row == Row::Import { text.trim().to_owned() } else { from.display().to_string() };
            state.preview = None;
            state.skipped.clear();
            shown.pick_rows();
            drop(shown);
            show_rows(open, false);
            if text.trim().is_empty() {
                return;
            }
            let saying = t!("Reading {}…", from.display());
            // Gezik's own backups are not checked: a broken settings.toml comes back as it was.
            let check = row == Row::Import;
            let job = move |store: &ConfigStore| crate::settings_backup::preview(&Folders::of(store), &from, check);
            return work(open, &saying, job, |open, result| {
                let Some(open) = open else { return };
                let programs = match result {
                    Ok(preview) => {
                        let programs = preview.programs.len();
                        open.shown.borrow_mut().backup.preview = Some(preview);
                        programs
                    }
                    Err(why) => return say_bad(open, &why),
                };
                open.shown.borrow_mut().pick_rows();
                show_rows(open, false);
                // The Import or Cancel row is below the fold at the window's first size.
                let confirm = open.shown.borrow().backup_index(backup::Row::Confirm);
                if let Some(confirm) = confirm {
                    focus_row(open, confirm);
                }
                match programs {
                    0 => say(open, &t!("Untick what not to import, then choose Import in the last of these rows")),
                    n => say_bad(
                        open,
                        &tn!(
                            "{n} setting in it runs programs (the red row): import only files you trust"
                                | "{n} settings in it run programs (the red row): import only files you trust",
                            n
                        ),
                    ),
                }
            });
        }
        Row::Confirm => {
            if text != backup::IMPORT {
                state.preview = None;
                shown.pick_rows();
                drop(shown);
                show_rows(open, false);
                return say(open, &t!("Nothing imported"));
            }
            if state.busy {
                drop(shown);
                return say(open, &t("", BUSY));
            }
            let chosen = state.chosen();
            shown.pick_rows();
            drop(shown);
            if chosen.iter().any(|f| f.group == Group::Views) {
                flush_views();
            }
            show_rows(open, false);
            // The flushes are channel round trips to the writer threads (no UI, no watcher): safe here.
            let job = move |store: &ConfigStore| {
                store.flush_settings();
                store.flush_views();
                crate::settings_backup::import(&Folders::of(store), chosen, &crate::settings_backup::stamp(), &discard)
            };
            return work(open, &t!("Backing up, then importing…"), job, |open, result| {
                imported(open, result, &t!("Imported: Undo Import puts the files back"));
            });
        }
        Row::Undo => {
            let Some(last) = backup::last() else { return };
            drop(shown);
            if text != backup::UNDO {
                return;
            }
            flush_views();
            let job = move |store: &ConfigStore| {
                store.flush_settings();
                store.flush_views();
                crate::settings_backup::undo(&Folders::of(store), &last, &crate::settings_backup::stamp(), &discard)
            };
            return work(open, &t!("Undoing the import…"), job, |open, result| {
                imported(open, result, &t!("Undone: the files are as they were before the import"));
            });
        }
    }
    drop(shown);
    show_rows(open, false);
}

const BUSY: &str = tx!("Wait: Gezik is still reading or writing a zip");

/// A sync folder row's choice (spec 14 §8): a folder to keep the settings in (Enter), Use or
/// Replace, Open Settings Folder, Check Again, Stop, a conflicting copy's Review, a key's copy,
/// Merge or Cancel.
fn sync_chosen(open: &Open, row: backup::Row, text: &str) {
    use crate::settings_backup::{Found, Start};
    use backup::Row;
    let mut shown = open.shown.borrow_mut();
    let state = &mut shown.backup;
    match row {
        Row::Sync if state.synced.is_none() => {
            text.trim().clone_into(&mut state.sync_to);
            let typed = text.trim().trim_matches('"');
            if typed.is_empty() {
                return;
            }
            let folder = gezik_config::paths::KnownDirs::system().expand(typed);
            drop(shown);
            let cloud = crate::cloud::root_of(&folder).is_some();
            let saying = t!("Looking at {}…", folder.display());
            let job = move |store: &ConfigStore| -> Result<Option<std::path::PathBuf>, String> {
                store.flush_settings();
                let folders = Folders::of(store);
                match crate::settings_backup::look(&folders, &folder)? {
                    Found::Settings => Ok(Some(folder)),
                    Found::Empty => take_up(store, &folders, &folder, Start::Copy, cloud).map(|()| None),
                }
            };
            work(open, &saying, job, |open, result| match result {
                Ok(Some(folder)) => {
                    let Some(open) = open else { return };
                    open.shown.borrow_mut().backup.found = Some(folder);
                    open.shown.borrow_mut().pick_rows();
                    show_rows(open, false);
                    let at = open.shown.borrow().backup_index(backup::Row::Existing);
                    if let Some(at) = at {
                        focus_row(open, at);
                    }
                    say(open, &t!("That folder has Gezik settings already: choose below whose to keep"));
                }
                Ok(None) => {
                    moved(open, &t!("Settings are kept in the folder now; this computer's were backed up to backups/"))
                }
                Err(why) => {
                    if let Some(open) = open {
                        say_bad(open, &why);
                    }
                }
            });
        }
        Row::Existing => {
            let Some(folder) = state.found.take() else { return };
            shown.pick_rows();
            drop(shown);
            show_rows(open, false);
            let start = match text {
                backup::USE => Start::Use,
                backup::REPLACE => Start::Replace,
                _ => return say(open, &t!("Nothing changed")),
            };
            let cloud = crate::cloud::root_of(&folder).is_some();
            let job = move |store: &ConfigStore| {
                store.flush_settings();
                take_up(store, &Folders::of(store), &folder, start, cloud)
            };
            work(open, &t!("Backing up, then setting up the folder…"), job, |open, result| match result {
                Ok(()) => moved(open, &t!("Settings are kept in the folder now; a backup is in backups/")),
                Err(why) => {
                    if let Some(open) = open {
                        say_bad(open, &why);
                    }
                }
            });
        }
        Row::Sync => {
            drop(shown);
            match text {
                backup::OPEN_SYNC => open_folder_of(ConfigStore::shared_dir),
                backup::CHECK_AGAIN => {
                    say(open, &t!("Looking for the folder…"));
                    std::thread::spawn(|| {
                        let _ = crate::watcher::follow();
                        crate::watcher::reload();
                    });
                }
                backup::STOP => {
                    let job = move |store: &ConfigStore| -> Result<(), String> {
                        store.flush_settings();
                        crate::settings_backup::stop_sync(&Folders::of(store), &discard)?;
                        store.set_shared(None);
                        let _ = crate::watcher::follow();
                        crate::watcher::reload();
                        Ok(())
                    };
                    work(
                        open,
                        &t!("Backing up, then copying the settings back…"),
                        job,
                        |open, result: Result<(), String>| match result {
                            Ok(()) => {
                                moved(open, &t!("Settings are kept on this computer again; the folder is as it was"))
                            }
                            Err(why) => {
                                if let Some(open) = open {
                                    say_bad(open, &why);
                                }
                            }
                        },
                    );
                }
                _ => {}
            }
        }
        Row::Conflict(i) => {
            let Some(copy) = state.conflicts.get(i).cloned() else { return };
            drop(shown);
            if text != backup::REVIEW {
                return;
            }
            let job = move |store: &ConfigStore| review(store, copy);
            work(open, &t!("Reading the two copies…"), job, |open, result| {
                let Some(open) = open else { return };
                match result {
                    Ok(review) => {
                        let same = review.differences.is_empty();
                        open.shown.borrow_mut().backup.review = Some(review);
                        open.shown.borrow_mut().pick_rows();
                        show_rows(open, false);
                        let at = open.shown.borrow().backup_index(backup::Row::Merge);
                        if let Some(at) = at {
                            focus_row(open, at);
                        }
                        if same {
                            say(
                                open,
                                &t!("The copies are the same: Merge only moves the conflicting copy to the trash"),
                            );
                        } else {
                            say(open, &t!("Choose This copy or Other copy for each key, then Merge"));
                        }
                    }
                    Err(why) => say_bad(open, &why),
                }
            });
        }
        Row::Difference(i) => {
            if let Some(take) = state.review.as_mut().and_then(|r| r.take.get_mut(i)) {
                *take = text == backup::OTHER_COPY;
            }
            shown.pick_rows();
            drop(shown);
            show_rows(open, false);
        }
        Row::Merge => {
            let Some(review) = state.review.take() else { return };
            shown.pick_rows();
            drop(shown);
            show_rows(open, false);
            if text != backup::MERGE {
                return say(open, &t!("Nothing merged: both copies are as they were"));
            }
            let job = move |store: &ConfigStore| merge(store, &review);
            work(open, &t!("Merging…"), job, |open, result| {
                let Some(open) = open else { return };
                match result {
                    Ok(said) => say(open, &said),
                    Err(why) => say_bad(open, &why),
                }
            });
        }
        _ => {}
    }
}

/// The sync folder set up or left: the window shows where the settings are now (the reload that
/// follows fills the rows).
fn moved(open: Option<&Open>, done: &str) {
    let Some(open) = open else { return };
    let store = crate::windows::config();
    let synced = store.as_ref().filter(|s| s.is_synced()).map(ConfigStore::shared_dir);
    let mut shown = open.shown.borrow_mut();
    (shown.backup.synced, shown.backup.found, shown.backup.review) = (synced, None, None);
    shown.backup.cloud = store.is_some_and(|s| crate::cloud_sync::on(&s));
    (shown.backup.joining, shown.backup.deleting) = (false, false);
    if !shown.backup.cloud {
        shown.backup.code = None;
    }
    shown.backup.backups = None;
    shown.pick_rows();
    drop(shown);
    show_rows(open, false);
    say(open, done);
}

/// A Cloud Sync row's choice (spec 17 §5.4): Start Syncing, Join With a Code (then the code and
/// Enter), Sync Now, Show Code (then Copy), Stop Syncing, Delete from Server (then Delete or
/// Cancel), Start Syncing Again.
fn cloud_chosen(open: &Open, row: backup::Row, text: &str) {
    use crate::cloud_sync;
    use backup::Row;
    let mut shown = open.shown.borrow_mut();
    let state = &mut shown.backup;
    let server = state.server.clone();
    match (row, text) {
        (Row::Cloud, backup::START_CLOUD) => {
            drop(shown);
            let job = move |store: &ConfigStore| -> Result<String, String> {
                store.flush_settings();
                let code = cloud_sync::start(&Folders::of(store), &server, &discard)?;
                to_cloud(store);
                // The first round makes the box; offline, a later one does.
                cloud_sync::run(store, false, false);
                Ok(code)
            };
            work(open, &t!("Backing up, then starting Cloud Sync…"), job, |open, result| match result {
                Ok(code) => {
                    moved(open, &t!("Keep this code: another computer joins with it"));
                    let Some(open) = open else { return };
                    open.shown.borrow_mut().backup.code = Some(code);
                    show_cloud_row(open, Row::CloudCode);
                }
                Err(why) => {
                    if let Some(open) = open {
                        say_bad(open, &why);
                    }
                }
            });
        }
        (Row::Cloud, backup::JOIN_CLOUD) => {
            state.joining = true;
            drop(shown);
            show_cloud_row(open, Row::CloudJoin);
            say(open, &t!("Type the code from the other computer and press Enter"));
        }
        (Row::Cloud, backup::SYNC_NOW) => {
            drop(shown);
            let Some(store) = crate::windows::config() else { return };
            say(open, &t!("Syncing…"));
            std::thread::spawn(move || cloud_sync::run(&store, false, false));
        }
        (Row::Cloud, backup::SHOW_CODE) => {
            drop(shown);
            let job = |store: &ConfigStore| {
                cloud_sync::State::read(store.local_dir()).map(|state| gezik_config::cloud_sync::display(&state.code))
            };
            work(open, &t!("Reading the code…"), job, |open, code| {
                let Some(open) = open else { return };
                match code {
                    Some(code) => {
                        open.shown.borrow_mut().backup.code = Some(code);
                        show_cloud_row(open, Row::CloudCode);
                        say(open, &t!("Anyone with this code can read your settings"));
                    }
                    None => say_bad(open, &t!("Cannot read the code: cloud-sync.toml is missing or broken")),
                }
            });
        }
        (Row::Cloud, backup::STOP_CLOUD) => {
            drop(shown);
            let job = |store: &ConfigStore| -> Result<(), String> {
                store.flush_settings();
                cloud_sync::stop(&Folders::of(store), &discard)?;
                from_cloud(store);
                Ok(())
            };
            work(open, &t!("Backing up, then copying the settings back…"), job, |open, result| match result {
                Ok(()) => moved(open, &t!("Settings are kept on this computer again; the cloud copy is as it was")),
                Err(why) => {
                    if let Some(open) = open {
                        say_bad(open, &why);
                    }
                }
            });
        }
        (Row::Cloud, backup::DELETE_CLOUD) => {
            state.deleting = true;
            drop(shown);
            show_cloud_row(open, Row::CloudDelete);
        }
        (Row::Cloud, backup::START_AGAIN) => {
            drop(shown);
            let job = |store: &ConfigStore| -> Result<(), String> {
                cloud_sync::again(store.local_dir()).map_err(|err| gezik_platform::fs::describe(&err))?;
                cloud_sync::run(store, false, false);
                Ok(())
            };
            work(open, &t!("Starting Cloud Sync again…"), job, |open, result| {
                let Some(open) = open else { return };
                match result {
                    Ok(()) => say(open, &cloud_sync::status()),
                    Err(why) => say_bad(open, &why),
                }
                show_rows(open, false);
            });
        }
        (Row::CloudJoin, typed) => {
            typed.trim().clone_into(&mut state.join_code);
            drop(shown);
            if typed.trim().is_empty() {
                return;
            }
            let typed = typed.to_owned();
            let job = move |store: &ConfigStore| -> Result<(), String> {
                store.flush_settings();
                let folders = Folders::of(store);
                cloud_sync::join(&folders, &server, &typed, &cloud_sync::system_http, &discard)
                    .map_err(|failure| failure.text())?;
                to_cloud(store);
                Ok(())
            };
            work(open, &t!("Looking for the cloud copy…"), job, |open, result| match result {
                Ok(()) => {
                    if let Some(open) = open {
                        open.shown.borrow_mut().backup.join_code.clear();
                    }
                    moved(open, &t!("Your previous settings were backed up. Restore Backup ▸ brings them back."));
                }
                Err(why) => {
                    if let Some(open) = open {
                        say_bad(open, &why);
                    }
                }
            });
        }
        (Row::CloudCode, backup::COPY_CODE) => {
            let code = state.code.clone().unwrap_or_default();
            drop(shown);
            match gezik_platform::clipboard::write_text(&code) {
                Ok(()) => say(open, &t!("Copied the code")),
                Err(_) => say_bad(open, &t!("Cannot use the clipboard")),
            }
        }
        (Row::CloudDelete, backup::DELETE) => {
            state.deleting = false;
            drop(shown);
            let job = |store: &ConfigStore| -> Result<(), String> {
                store.flush_settings();
                cloud_sync::delete(store.local_dir(), &cloud_sync::system_http).map_err(|failure| failure.text())?;
                cloud_sync::stop(&Folders::of(store), &discard)?;
                from_cloud(store);
                Ok(())
            };
            work(open, &t!("Deleting the cloud copy…"), job, |open, result| match result {
                Ok(()) => moved(open, &t!("The cloud copy is deleted; settings are kept on this computer")),
                Err(why) => {
                    if let Some(open) = open {
                        say_bad(open, &why);
                    }
                }
            });
        }
        (Row::CloudDelete, _) => {
            state.deleting = false;
            drop(shown);
            show_cloud_row(open, Row::Cloud);
            say(open, &t!("Nothing deleted"));
        }
        _ => {}
    }
}

/// The rows again, the keyboard in Cloud Sync's row `row`.
fn show_cloud_row(open: &Open, row: backup::Row) {
    open.shown.borrow_mut().pick_rows();
    show_rows(open, false);
    let at = open.shown.borrow().backup_index(row);
    if let Some(at) = at {
        focus_row(open, at);
    }
}

/// The store moves to the cloud sync's folder (Start, Join), which is watched from now on.
fn to_cloud(store: &ConfigStore) {
    store.set_shared(Some(store.local_dir().join(crate::cloud_sync::FOLDER)));
    crate::cloud_sync::reset();
    let _ = crate::watcher::follow();
    crate::watcher::reload();
}

/// The store is back in this computer's folder (Stop, Delete from Server).
fn from_cloud(store: &ConfigStore) {
    store.set_shared(None);
    crate::cloud_sync::reset();
    let _ = crate::watcher::follow();
    crate::watcher::reload();
}

/// `cloud-sync-show`: the Sync and Backup page with the code shown (when Cloud Sync is on).
pub fn open_cloud_code() {
    let Some(open) = open_at(Page::SyncAndBackup) else { return };
    let on = open.shown.borrow().backup.cloud;
    if on {
        cloud_chosen(&open, backup::Row::Cloud, backup::SHOW_CODE);
    } else {
        show_cloud_row(&open, backup::Row::Cloud);
        say(&open, &t!("Cloud Sync is off: Start Syncing or Join With a Code"));
    }
}

/// Takes up sync folder `folder` (spec 14 §8.1) and moves the store there; in a cloud folder its
/// files are kept on this computer (not only online).
fn take_up(
    store: &ConfigStore,
    folders: &Folders,
    folder: &std::path::Path,
    start: crate::settings_backup::Start,
    cloud: bool,
) -> Result<(), String> {
    let machine = gezik_platform::system::machine_name();
    crate::settings_backup::start_sync(folders, folder, start, machine.as_deref(), &discard)?;
    if cloud {
        let _ = gezik_platform::cloud_pin::keep(folder);
    }
    store.set_shared(Some(folder.to_path_buf()));
    let _ = crate::watcher::follow();
    crate::watcher::reload();
    Ok(())
}

/// Reads conflicting copy `copy` and the file it is of, and lists the keys they differ in.
fn review(store: &ConfigStore, copy: String) -> Result<backup::Review, String> {
    let dir = store.shared_dir();
    let (folder, name) = match copy.split_once('/') {
        Some((folder, name)) => (dir.join(folder), name.to_owned()),
        None => (dir.clone(), copy.clone()),
    };
    let machines = gezik_config::sync_folder::machines(&dir);
    let found = gezik_config::sync_folder::conflict_of(&name, &machines).ok_or_else(|| t!("Not a conflicting copy"))?;
    let (original, numbered) = (found.original, found.numbered);
    let read = |name: &str| {
        std::fs::read_to_string(folder.join(name))
            .map(|text| text.trim_start_matches('\u{feff}').to_owned())
            .map_err(|err| t!("Cannot read {0}: {1}", name, gezik_platform::fs::describe(&err)))
    };
    let (this, other) = (read(&original)?, read(&name)?);
    let differences = gezik_config::sync_folder::differences(&this, &other)?;
    let take = vec![false; differences.len()];
    let original = if folder == dir { original } else { format!("themes/{original}") };
    Ok(backup::Review { copy, original, other, differences, take, numbered })
}

/// Writes the keys taken from the other copy into the file it is of (settings.toml through the
/// writer, key by key; a theme rewritten the same careful way), then the copy goes to the trash.
fn merge(store: &ConfigStore, review: &backup::Review) -> Result<String, String> {
    let taken: Vec<&gezik_config::sync_folder::Difference> =
        review.differences.iter().zip(&review.take).filter(|(_, take)| **take).map(|(d, _)| d).collect();
    let dir = store.shared_dir();
    let path_of = |name: &str| name.split('/').fold(dir.clone(), |path, part| path.join(part));
    if review.original == "settings.toml" {
        for difference in &taken {
            let change = SettingsChange::FromCopy { path: difference.path.clone(), other: review.other.clone() };
            match store.save_settings(&change) {
                Err(w) if !gezik_config::settings_writer::kept(&w) => return Err(t!("Not merged: {}", w)),
                _ => {}
            }
        }
    } else if !taken.is_empty() {
        let edit = |text: &str| {
            taken.iter().try_fold(text.to_owned(), |text, d| {
                gezik_config::sync_folder::with_item_from(&text, &review.other, &d.path)
            })
        };
        gezik_config::settings_writer::rewrite(&path_of(&review.original), "", &edit, &|| {}).map_err(|failed| {
            t!("Not merged: {0} could not be written ({1})", review.original, format!("{failed:?}"))
        })?;
    }
    let n = taken.len();
    // A copy named only by a number (`settings (1).toml`) may be a file of the user's: it stays.
    if review.numbered {
        return Ok(tn!(
            "Merged {n} key into {0}; {1} stays where it is (it may be a file of yours): move it away to stop the note"
                | "Merged {n} keys into {0}; {1} stays where it is (it may be a file of yours): move it away to stop the note",
            n,
            review.original,
            review.copy
        ));
    }
    match gezik_platform::fs::trash(&path_of(&review.copy)) {
        Ok(_) => Ok(tn!(
            "Merged {n} key into {}; the conflicting copy is in the trash"
                | "Merged {n} keys into {}; the conflicting copy is in the trash",
            n,
            review.original
        )),
        Err(err) => Ok(tn!(
            "Merged {n} key into {0}, but the conflicting copy could not go to the trash ({1}): delete it yourself"
                | "Merged {n} keys into {0}, but the conflicting copy could not go to the trash ({1}): delete it yourself",
            n,
            review.original,
            gezik_platform::fs::describe(&err)
        )),
    }
}

/// An import's or undo's outcome: Undo Import follows it, the folder views in memory too.
fn imported(open: Option<&Open>, result: Result<crate::settings_backup::Done, String>, done: &str) {
    let ok = result.is_ok();
    match result {
        Ok(outcome) => {
            let undone = outcome.undo.replaced.is_empty() && outcome.undo.created.is_empty();
            backup::set_last((!undone).then_some(outcome.undo));
            if let Some(text) = outcome.views {
                let folders = gezik_config::views_file::parse_views(&text).unwrap_or_default();
                let memory = gezik_core::view_memory::ViewMemory::from_folders(folders);
                crate::windows::with_focused(|_| crate::panes::with_active(|p| p.view.replace_memory(memory)));
            }
        }
        Err(why) => {
            if let Some(open) = open {
                say_bad(open, &why);
            }
        }
    }
    let Some(open) = open else { return };
    open.shown.borrow_mut().backup.backups = None;
    open.shown.borrow_mut().pick_rows();
    show_rows(open, false);
    if ok {
        say(open, done);
    }
}

/// An old backup goes to the trash (kept when it cannot).
fn discard(path: &std::path::Path) {
    let _ = gezik_platform::fs::trash(path);
}

/// The folder views changed but not yet handed to their writer go now (an export or import
/// of views.toml reads the file).
fn flush_views() {
    crate::windows::with_focused(|_| crate::panes::with_active(|p| p.view.flush_memory()));
}

/// Runs `job` on a thread with the config store, then `done` on the UI thread with the window
/// if it is still open. One at a time.
fn work<R: Send + 'static>(
    open: &Open,
    saying: &str,
    job: impl FnOnce(&ConfigStore) -> R + Send + 'static,
    done: fn(Option<&Open>, R),
) {
    let Some(store) = crate::windows::config() else { return };
    if std::mem::replace(&mut open.shown.borrow_mut().backup.busy, true) {
        return say(open, &t("", BUSY));
    }
    say(open, saying);
    let spawned = std::thread::Builder::new().name("settings backup".into()).spawn(move || {
        let result = job(&store);
        let _ = slint::invoke_from_event_loop(move || {
            let open = current();
            if let Some(open) = &open {
                open.shown.borrow_mut().backup.busy = false;
            }
            done(open.as_deref(), result);
        });
    });
    if spawned.is_err() {
        open.shown.borrow_mut().backup.busy = false;
        say_bad(open, &t!("Cannot start a thread"));
    }
}

/// Lists the backups on a thread for Restore Backup.
fn list_backups(open: &Open) {
    let Some(store) = crate::windows::config() else { return };
    if std::mem::replace(&mut open.shown.borrow_mut().backup.listing, true) {
        return;
    }
    std::thread::spawn(move || {
        let names = crate::settings_backup::backups(&Folders::of(&store));
        let _ = slint::invoke_from_event_loop(move || {
            let Some(open) = current() else { return };
            open.shown.borrow_mut().backup.listing = false;
            open.shown.borrow_mut().backup.backups = Some(names);
            open.shown.borrow_mut().pick_rows();
            show_rows(&open, false);
        });
    });
}

/// Shows theme `id` in every window without writing it ("" or "auto": back to the theme in
/// effect, a moment later so that moving from one choice to the next does not flash).
fn preview(id: &str) {
    preview_theme(id, None);
}

/// `preview`, with `text` (a theme not installed) as theme `id`'s file.
fn preview_theme(id: &str, text: Option<&str>) {
    let Some(open) = current() else { return };
    let turn = open.previews.get() + 1;
    open.previews.set(turn);
    if id.is_empty() || id == "auto" {
        slint::Timer::single_shot(Duration::from_millis(150), move || {
            if current().is_some_and(|open| open.previews.get() == turn) {
                end_preview_now();
            }
        });
        return;
    }
    let Some(files) = crate::windows::files() else { return };
    let files = gezik_config::lock(&files);
    let resolved = match text {
        Some(text) => {
            let mut themes = files.themes.clone();
            themes.insert(id.to_owned(), text.to_owned());
            gezik_config::theme::resolve_theme(id, &themes, &mut Vec::new())
        }
        None => gezik_config::theme::resolve_theme(id, &files.themes, &mut Vec::new()),
    };
    drop(files);
    let Ok(mut theme) = resolved else { return };
    let compact =
        crate::windows::loaded().is_some_and(|l| l.settings.density == gezik_config::settings::Density::Compact);
    if compact {
        theme.metrics = theme.metrics.compact();
    }
    crate::windows::for_each(|window| crate::theme_bridge::apply(window, &theme));
}

/// Back to the theme the settings say.
fn end_preview_now() {
    let Some(theme) = crate::windows::loaded().and_then(|l| l.theme.clone()) else { return };
    if crate::theme_bridge::current().is_some_and(|shown| shown == theme) {
        return;
    }
    crate::windows::for_each(|window| crate::theme_bridge::apply(window, &theme));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn themes_languages_and_the_tray_show_words_not_values() {
        let field = |key: &str| FIELDS.iter().find(|f| f.key == key).unwrap();
        assert_eq!(choice_label(field("theme"), "my-own", &[]), "my-own");
        assert!(THEME_LABELS.iter().all(|id| *id == "auto" || BUILTIN_THEMES.contains(id)));
        assert!(BUILTIN_THEMES.iter().all(|id| THEME_LABELS.contains(id)), "a new built-in theme needs its label");
        let languages = ["auto — System: English".to_owned(), "tr — Türkçe".to_owned()];
        assert_eq!(choice_label(field("language"), "tr", &languages), "Türkçe");
        assert_eq!(choice_label(field("language"), "auto", &languages), "System: English");
        assert_eq!(choice_label(field("tray"), "false", &[]), "Off");
        assert_eq!(choice_label(field("hotkey"), "ctrl+alt+g", &[]), "ctrl+alt+g");
    }

    /// The Appearance page, for the pictures of backdrop.rs.
    pub(crate) fn open_appearance() {
        open_at(Page::Appearance);
    }

    /// A stand-in for the system's dialog: whether it is open.
    struct StandIn(Rc<Cell<bool>>);

    impl Drop for StandIn {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    /// Browse… with a stand-in for the dialog (no test opens a real one).
    #[test]
    fn browse_writes_the_chosen_picture_and_nothing_else() {
        let root = std::env::temp_dir().join(format!("gezik-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("files")).unwrap();
        let store = ConfigStore::new(root.join("config"));
        store.ensure_initialized().unwrap();
        crate::windows::tests::platform();
        let (window, _process) = crate::windows::tests::whole_window(&store, root.join("files"));
        let written = || {
            crate::background::flush();
            store.written_backgrounds().unwrap().concat()
        };
        // The files Gezik keeps.
        let kept = || -> Vec<String> {
            let folder = store.local_dir().join("backgrounds");
            std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
        };
        let is_open = Rc::new(Cell::new(false));
        let asked = Cell::new(0);
        // Presses Browse…: the number the dialog's answer comes back with.
        let press = || {
            browse(&current().unwrap(), |folders, _done| {
                asked.set(asked.get() + 1);
                assert!(
                    folders.iter().all(|f| f.is_absolute()),
                    "a system without a Pictures folder gives none: {folders:?}"
                );
                is_open.set(true);
                Ok(Box::new(StandIn(is_open.clone())))
            });
            current().unwrap().choosing.borrow().as_ref().unwrap().0
        };
        let status = || {
            let open = current().unwrap();
            (open.window.get_status().to_string(), open.window.get_status_bad())
        };
        open_at(Page::General);

        // Cancelled, and a second press while the dialog is up.
        let first = press();
        assert_eq!((press(), asked.get()), (first, 1), "one dialog at a time");
        chosen(first, Ok(None));
        assert_eq!((written().as_str(), is_open.get()), ("", false));

        // Chosen, with the row out of sight (another page): spaces, quotes, other letters.
        let folder = root.join("My Pictures");
        std::fs::create_dir_all(&folder).unwrap();
        let picture = |name: &str| {
            let path = folder.join(name);
            image::RgbImage::new(2, 2).save_with_format(&path, image::ImageFormat::Png).unwrap();
            path
        };
        let path = "Çiçek 'ığ' 海.jpg".to_owned();
        chosen(press(), Ok(Some(picture(&path))));
        assert_eq!((written(), is_open.get(), kept()), (path.clone(), false, vec![path.clone()]));

        // No dialog: said, nothing written, the next press asks again.
        browse(&current().unwrap(), |_, _| Err("no portal".to_owned()));
        assert_eq!(status(), ("Cannot open the file chooser: no portal".to_owned(), true));
        chosen(press(), Err("lost".to_owned()));
        assert_eq!((status().1, written()), (true, path.clone()));

        // Settings closed meanwhile: the dialog goes, and its late answer is nobody's, not even
        // the next dialog's.
        let late = press();
        close();
        assert!(!is_open.get(), "the dialog closes with Settings");
        chosen(late, Ok(Some(picture("late.png"))));
        open_at(Page::Appearance);
        let next = press();
        chosen(late, Ok(Some(picture("late.png"))));
        assert!(is_open.get());
        assert_eq!(written(), path);
        chosen(next, Ok(Some(picture("next.png"))));
        assert_eq!((written(), kept()), ("next.png".to_owned(), vec!["next.png".to_owned()]));

        // Typed, in quotes as Copy as Path gives it; Enter and leaving the field copy it once.
        let field = FIELDS.iter().position(|f| f.key == PICTURE).unwrap();
        let typed = format!("\"{}\"", picture("typed.png").display());
        commit(&current().unwrap(), field, &typed);
        written();
        commit(&current().unwrap(), field, &typed);
        assert_eq!((written(), kept()), ("typed.png".to_owned(), vec!["typed.png".to_owned()]));
        refresh(&store.read_files());
        assert_eq!(current().unwrap().shown.borrow().value(field), Some("typed.png"));
        // A bare name that is not in the folder, and a file that is no picture: as it was.
        for wrong in ["gone.png".to_owned(), store.shared_dir().join("settings.toml").display().to_string()] {
            commit(&current().unwrap(), field, &wrong);
            assert_eq!((written(), kept()), ("typed.png".to_owned(), vec!["typed.png".to_owned()]), "{wrong}");
        }
        // Clear and Reset to Default take the copy too.
        commit(&current().unwrap(), field, "");
        assert_eq!((written(), kept()), (String::new(), vec![]));
        close();
        drop(window);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Browse… and Clear by keyboard and pointer; Clear is there only with a path.
    #[test]
    fn the_buttons_beside_the_picture_s_path() {
        use slint::platform::{Key, PointerEventButton, WindowEvent};
        crate::windows::tests::platform();
        let shown = shown("[layout]\nbackground-picture = 'D:/Pictures/sea.jpg'\n");
        let at = |key: &str| FIELDS.iter().position(|f| f.key == key).unwrap();
        assert!(!shown.item(at("start-folder")).browse, "only this path has it");
        let window = SettingsWindow::new().unwrap();
        let adapter = crate::windows::tests::last_adapter();
        adapter.set_size(slint::PhysicalSize::new(820, 500));
        let rows = Rc::new(VecModel::from(vec![shown.item(at(PICTURE))]));
        window.set_rows(rows.clone().into());
        let said = Rc::<RefCell<Vec<String>>>::default();
        window.on_button({
            let said = said.clone();
            move |_| said.borrow_mut().push("browse".to_owned())
        });
        window.on_commit({
            let said = said.clone();
            move |_, text| {
                said.borrow_mut().push(format!("write '{text}'"));
                let mut item = rows.row_data(0).unwrap();
                item.value = text;
                rows.set_row_data(0, item);
            }
        });
        window.show().unwrap();
        let settle = || {
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                adapter.request_redraw();
                adapter.draw_if_needed(|renderer| {
                    let mut buffer = vec![slint::Rgb8Pixel::default(); 820 * 500];
                    renderer.render(&mut buffer, 820);
                });
            }
        };
        settle();
        window.set_focus_row(0);
        settle();
        let key = |text: slint::SharedString| {
            adapter.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            adapter.dispatch_event(WindowEvent::KeyReleased { text });
            settle();
        };
        let taken = || std::mem::take(&mut *said.borrow_mut());
        // From the field: Browse…, then Clear.
        key(Key::Tab.into());
        key(" ".into());
        assert_eq!(taken(), ["browse"]);
        key(Key::Tab.into());
        key(Key::Return.into());
        assert_eq!(taken(), ["write ''"]);
        // The field has the keyboard now; Clear is gone from the Tab order.
        key("x".into());
        assert!(taken().is_empty());
        key(Key::Tab.into());
        assert_eq!(taken(), ["write 'x'"], "typing still works");
        key(Key::Return.into());
        assert_eq!(taken(), ["browse"]);
        let click = |x: f32| {
            let position = slint::LogicalPosition::new(x, 74.0);
            let button = PointerEventButton::Left;
            adapter.dispatch_event(WindowEvent::PointerMoved { position });
            adapter.dispatch_event(WindowEvent::PointerPressed { position, button });
            adapter.dispatch_event(WindowEvent::PointerReleased { position, button });
            settle();
        };
        // The field begins at the left edge, not under the buttons.
        click(440.0);
        key(Key::End.into());
        key("y".into());
        key(Key::Tab.into());
        assert_eq!(taken(), ["write 'xy'"]);
        // Clear is back at the right edge.
        click(780.0);
        assert_eq!(taken(), ["write ''"]);
    }

    /// The keys, the pointer and the ends of a percentage, and what is written.
    #[test]
    fn a_slider_writes_when_the_key_or_the_button_comes_up() {
        use slint::platform::{Key, PointerEventButton, WindowEvent};
        crate::windows::tests::platform();
        let shown = shown("[layout]\nbackground-opacity = 20\n");
        let at = FIELDS.iter().position(|f| f.key == "background-opacity").unwrap();
        let window = SettingsWindow::new().unwrap();
        let adapter = crate::windows::tests::last_adapter();
        adapter.set_size(slint::PhysicalSize::new(720, 500));
        let rows = Rc::new(VecModel::from(vec![shown.item(at)]));
        window.set_rows(rows.clone().into());
        let written = Rc::<RefCell<Vec<String>>>::default();
        let to = written.clone();
        window.on_commit(move |_, text| {
            to.borrow_mut().push(text.to_string());
            // As when settings.toml is read again.
            let mut item = rows.row_data(0).unwrap();
            item.value = text;
            rows.set_row_data(0, item);
        });
        window.show().unwrap();
        let settle = || {
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
                adapter.request_redraw();
                adapter.draw_if_needed(|renderer| {
                    let mut buffer = vec![slint::Rgb8Pixel::default(); 720 * 500];
                    renderer.render(&mut buffer, 720);
                });
            }
        };
        settle();
        window.set_focus_row(0);
        settle();
        let taken = || std::mem::take(&mut *written.borrow_mut());
        let press = |key: Key, times: usize| {
            for _ in 0..times {
                adapter.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            }
            assert!(taken().is_empty(), "nothing is written while the key is down");
            adapter.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            settle();
            taken()
        };
        assert_eq!(press(Key::RightArrow, 3), ["23"]);
        assert_eq!(press(Key::PageUp, 1), ["28"]);
        assert_eq!(press(Key::End, 1), ["35"]);
        assert!(press(Key::RightArrow, 2).is_empty(), "no further than the end");
        assert_eq!(press(Key::Home, 1), ["5"]);

        // Dragged from the middle of the bar past its end.
        let (start, end) = (slint::LogicalPosition::new(560.0, 74.0), slint::LogicalPosition::new(719.0, 74.0));
        let button = PointerEventButton::Left;
        adapter.dispatch_event(WindowEvent::PointerMoved { position: start });
        adapter.dispatch_event(WindowEvent::PointerPressed { position: start, button });
        adapter.dispatch_event(WindowEvent::PointerMoved { position: end });
        assert!(taken().is_empty(), "nothing is written while it is dragged");
        adapter.dispatch_event(WindowEvent::PointerReleased { position: end, button });
        settle();
        assert_eq!(taken(), ["35"]);
    }

    impl Shown {
        /// The change typing `input` in row `row` writes.
        fn change(&self, row: usize, input: &str) -> Result<Option<SettingsChange>, String> {
            self.change_field(*self.rows.get(row).ok_or_else(String::new)?, input)
        }
    }

    fn shown(text: &str) -> Shown {
        let mut shown =
            Shown { described: schema::describe(gezik_config::store::SETTINGS_TEMPLATE), ..Shown::default() };
        let mut files = ConfigFiles { settings: Some(text.to_owned()), ..ConfigFiles::default() };
        files.themes.insert("nord".to_owned(), String::new());
        files.themes.insert("dark".to_owned(), String::new());
        shown.read(&files, &Settings::default());
        shown.pick_rows();
        shown
    }

    fn row_of(shown: &Shown, path: &str) -> usize {
        shown.rows.iter().position(|&i| FIELDS[i].path() == path).unwrap()
    }

    #[test]
    fn a_page_shows_its_fields_and_a_search_every_page() {
        let mut s = shown("");
        let general: Vec<String> = s.rows.iter().map(|&i| FIELDS[i].path()).collect();
        assert_eq!(general[..3], ["language", "start-folder", "max-fps"]);
        s.page = 1;
        s.pick_rows();
        assert!(s.rows.iter().all(|&i| FIELDS[i].page == Page::Appearance));
        s.query = "confirm".to_owned();
        s.pick_rows();
        let found: Vec<String> = s.rows.iter().map(|&i| FIELDS[i].path()).collect();
        assert!(
            found.contains(&"files.confirm-trash".to_owned()) && found.contains(&"panes.confirm".to_owned()),
            "{found:?}"
        );
    }

    #[test]
    fn a_sync_folder_set_up_changes_the_rows_in_place() {
        let mut s = shown(
            "[layout]
density = \"compact\"
",
        );
        let row = s.rows[row_of(&s, "start-folder")];
        let before = s.item(row);
        assert!(same(&before, &s.item(row)));
        s.backup.synced = Some(std::path::PathBuf::from("sync"));
        let after = s.item(row);
        assert_eq!((before.place, after.place), (0, 1));
        assert!(!same(&before, &after), "the row is replaced: its menu offers Only on This Computer");
    }

    #[test]
    fn rows_say_the_value_or_the_default() {
        let mut s = shown("[layout]\ndensity = \"compact\"\n");
        s.page = 1;
        s.pick_rows();
        let density = s.item(s.rows[row_of(&s, "layout.density")]);
        assert_eq!((density.value.as_str(), density.is_default, density.kind), ("compact", false, 1));
        assert_eq!(density.options.row_count(), 2);
        let sidebar = s.item(s.rows[row_of(&s, "layout.sidebar")]);
        assert_eq!((sidebar.value.as_str(), sidebar.is_default), ("left", true));
        let theme = s.item(s.rows[row_of(&s, "theme")]);
        let options: Vec<String> = theme.options.iter().map(|o| o.to_string()).collect();
        assert_eq!(
            options,
            ["auto", "light", "dark", "classic-light", "classic-dark", "nord"],
            "a file shadowing a built-in once"
        );
        let light = s.item(s.rows[row_of(&s, "theme-light")]);
        assert!(!light.options.iter().any(|o| o == "auto"));
    }

    #[test]
    fn a_change_is_checked_before_it_is_written() {
        let s = shown("max-fps = 120\n");
        let fps = row_of(&s, "max-fps");
        assert_eq!(
            s.change(fps, "60"),
            Ok(Some(SettingsChange::Value { table: None, key: "max-fps".into(), value: Some("60".into()) }))
        );
        assert_eq!(s.change(fps, "120"), Ok(None), "the same value: nothing written");
        assert_eq!(s.change(fps, "sixty"), Err("Type a whole number".to_owned()));
        assert!(s.change(fps, "5").unwrap_err().contains("max-fps"), "out of the parser's range: not written");
        let restore = row_of(&s, "session.restore");
        assert_eq!(
            s.change(restore, "true"),
            Ok(Some(SettingsChange::Value {
                table: Some("session".into()),
                key: "restore".into(),
                value: Some("true".into())
            })),
            "the default, written when it is not in the file"
        );
    }

    #[test]
    fn a_broken_file_makes_the_rows_read_only() {
        let s = shown("theme = \"auto\"\n[layout\n");
        assert!(s.broken.as_deref().is_some_and(|b| b.starts_with("settings.toml line 2: ")), "{:?}", s.broken);
        assert_eq!(s.change(0, "{home}/x"), Err("Fix settings.toml first".to_owned()));
        assert!(s.item(s.rows[0]).is_default, "no good text before: the defaults show");
        assert!(s.status().1 && s.status().0.starts_with("settings.toml line 2: "), "{:?}", s.status());
    }

    #[test]
    fn a_broken_file_shows_the_last_values_that_read() {
        let good =
            ConfigFiles { settings: Some("[files]\nconfirm-trash = true\n".to_owned()), ..ConfigFiles::default() };
        keep_last_good(&good);
        keep_last_good(&ConfigFiles { settings: Some("[files\n".to_owned()), ..ConfigFiles::default() });
        let s = shown("[files]\nconfirm-trash = true\n[layout\n");
        assert!(s.broken.is_some());
        let trash = s.item(s.rows[row_of(&s, "files.confirm-trash")]);
        assert_eq!((trash.value.as_str(), trash.is_default, trash.default.as_str()), ("true", false, "false"));
        let verify = s.item(s.rows[row_of(&s, "files.verify")]);
        assert_eq!((verify.is_default, verify.default.as_str()), (true, "false"), "the default text stays");
        LAST_GOOD.with(|l| l.borrow_mut().take());
    }

    #[test]
    fn the_advanced_page_counts_unknown_keys() {
        let mut s = shown("colour = 1\n");
        assert_eq!(s.status(), ("Type in the box above to search every page".to_owned(), false));
        s.page = Page::ALL.iter().position(|p| *p == Page::Advanced).unwrap();
        s.pick_rows();
        assert!(s.status().0.starts_with("1 key Gezik does not know"), "{:?}", s.status());
        assert!(s.rows.iter().all(|&i| FIELDS[i].kind == Kind::List));
    }

    #[test]
    fn the_keyboard_page_and_a_search_show_the_shortcuts_after_the_fields() {
        let mut s = shown("");
        assert!(s.key_rows.is_empty(), "General has none");
        s.page = Page::ALL.iter().position(|p| *p == Page::Keyboard).unwrap();
        s.pick_rows();
        assert_eq!(s.key_rows.len(), s.keys.len());
        assert_eq!((s.key_of(s.rows.len() - 1), s.key_of(s.rows.len())), (None, Some(s.key_rows[0])));
        s.query = "new-tab".to_owned();
        s.pick_rows();
        let titles: Vec<&str> = s.key_rows.iter().map(|&k| s.keys[k].title.as_str()).collect();
        assert_eq!(titles, ["New Tab"]);
        s.query = "no such thing".to_owned();
        s.pick_rows();
        assert_eq!(s.status().0, "No setting matches");
    }
}
