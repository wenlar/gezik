//! The Sync and Backup page's rows (spec 14 §7): Export Settings (a zip's path and Enter, two
//! boxes for what goes in), Import Settings (a zip's path and Enter: what it would change, the
//! settings in it that run programs in a red row of their own, a box for each kind of file,
//! then Import or Cancel), Restore Backup (the last 10) and Undo Import. Before them the sync
//! folder's (spec 14 §8): Keep Settings in a Folder (a path and Enter; Use or Replace when it
//! has settings already), or the folder in use, its conflicting copies and their Review (a row
//! per key that differs, This copy or Other copy, then Merge or Cancel). The files are read and
//! written on a thread (`crate::settings_backup`); these rows only show its outcome.

use std::cell::RefCell;

use std::path::PathBuf;

use gezik_config::bundle::{self, Group};
use gezik_config::sync_folder::Difference;
use gezik_i18n::{t, tn, tx};
use slint::{ModelRc, SharedString, VecModel};

use crate::SettingItem;
use crate::settings_backup::{Change, Incoming, Preview, Undo};

pub(super) const IMPORT: &str = tx!("Import");
pub(super) const UNDO: &str = tx!("Undo");
pub(super) const OPEN_DATA: &str = tx!("Open Data Folder");
pub(super) const OPEN_SYNC: &str = tx!("Open Settings Folder");
pub(super) const CHECK_AGAIN: &str = tx!("Check Again");
pub(super) const STOP: &str = tx!("Stop Keeping Settings There");
pub(super) const USE: &str = tx!("Use the Settings in This Folder");
pub(super) const REPLACE: &str = tx!("Replace Them with This Computer's");
pub(super) const REVIEW: &str = tx!("Review…");
pub(super) const THIS_COPY: &str = tx!("This copy");
pub(super) const OTHER_COPY: &str = tx!("Other copy");
pub(super) const MERGE: &str = tx!("Merge");
pub(super) const CANCEL: &str = tx!("Cancel");
pub(super) const CHECK_NOW: &str = tx!("Check Now");
pub(super) const START_CLOUD: &str = tx!("Start Syncing…");
pub(super) const JOIN_CLOUD: &str = tx!("Join With a Code…");
pub(super) const SYNC_NOW: &str = tx!("Sync Now");
pub(super) const SHOW_CODE: &str = tx!("Show Code");
pub(super) const STOP_CLOUD: &str = tx!("Stop Syncing");
pub(super) const DELETE_CLOUD: &str = tx!("Delete from Server…");
pub(super) const START_AGAIN: &str = tx!("Start Syncing Again");
pub(super) const COPY_CODE: &str = tx!("Copy");
pub(super) const DELETE: &str = tx!("Delete");

thread_local! {
    /// The last import of this run, for Undo Import (it outlives the window).
    static LAST: RefCell<Option<Undo>> = const { RefCell::new(None) };
}

pub(super) fn last() -> Option<Undo> {
    LAST.with(|l| l.borrow().clone())
}

pub(super) fn set_last(undo: Option<Undo>) {
    LAST.with(|l| *l.borrow_mut() = undo);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Row {
    /// General's last row (2026-10-14 güncelleme spec): the last update check and Check Now.
    Updates,
    /// Portable mode's data folder (spec 14 §9.1).
    Portable,
    /// Keep Settings in a Folder, or the sync folder in use (spec 14 §8).
    Sync,
    /// The folder chosen has settings already: Use or Replace.
    Existing,
    /// Cloud Sync (spec 17 §5.4): Start or Join, or how it went and its buttons.
    Cloud,
    /// Join With a Code's code.
    CloudJoin,
    /// The code shown, with Copy.
    CloudCode,
    /// Delete from Server's Delete or Cancel.
    CloudDelete,
    /// A conflicting copy in the sync folder.
    Conflict(usize),
    /// A key the copies under review differ in.
    Difference(usize),
    Merge,
    Export,
    Templates,
    Views,
    Import,
    Group(Group),
    Programs,
    Confirm,
    Restore,
    Undo,
}

#[derive(Default)]
pub(super) struct Backup {
    /// Export Settings' zip, as typed.
    pub export_to: String,
    pub without_templates: bool,
    pub with_views: bool,
    /// Import Settings' zip, as typed, and what it would do.
    pub import_from: String,
    pub preview: Option<Preview>,
    /// The kinds of file unticked for the import.
    pub skipped: Vec<Group>,
    /// The backups, newest first (`None`: not looked at yet).
    pub backups: Option<Vec<String>>,
    pub listing: bool,
    /// A zip is being read or written.
    pub busy: bool,
    /// Keep Settings in a Folder's folder, as typed.
    pub sync_to: String,
    /// The sync folder in use (`None`: none) and whether it could not be read.
    pub synced: Option<PathBuf>,
    pub offline: bool,
    /// Settings changes waiting for the sync folder.
    pub unsaved: usize,
    /// A cloud folder to suggest (OneDrive's, Dropbox's…).
    pub suggest: Option<PathBuf>,
    /// The folder chosen that has settings already, while Use or Replace is asked.
    pub found: Option<PathBuf>,
    /// The sync folder's conflicting copies (`settings (1).toml`, `themes/nord (1).toml`).
    pub conflicts: Vec<String>,
    pub review: Option<Review>,
    /// The shared folder is the cloud sync's.
    pub cloud: bool,
    /// `[cloud-sync] server`.
    pub server: String,
    /// Join With a Code chosen, and its code as typed.
    pub joining: bool,
    pub join_code: String,
    /// The code shown (Start Syncing, Show Code).
    pub code: Option<String>,
    /// Delete from Server asked.
    pub deleting: bool,
}

/// A conflicting copy under review (spec 14 §8.3): the keys it differs in, and those taken from it.
#[derive(Debug, Clone)]
pub struct Review {
    /// The copy and the file it is of, as named in the sync folder (`themes/nord (1).toml`).
    pub copy: String,
    pub original: String,
    /// The copy's text.
    pub other: String,
    pub differences: Vec<Difference>,
    /// Per difference: Other copy chosen.
    pub take: Vec<bool>,
    /// Only a number in its name says it is a copy: Merge leaves it where it is.
    pub numbered: bool,
}

impl Backup {
    /// The kinds of file Export Settings writes.
    pub fn export_groups(&self) -> Vec<Group> {
        Group::ALL
            .into_iter()
            .filter(|g| match g {
                Group::Templates => !self.without_templates,
                Group::Views => self.with_views,
                _ => true,
            })
            .collect()
    }

    /// The rows a search for `query` shows (all without one).
    pub fn rows(&self, query: &str) -> Vec<Row> {
        let portable = gezik_config::paths::location().dirs.as_ref().is_some_and(|d| d.portable);
        let mut all = if portable { vec![Row::Portable] } else { Vec::new() };
        all.push(Row::Sync);
        if self.found.is_some() {
            all.push(Row::Existing);
        }
        if self.synced.is_some() {
            all.extend((0..self.conflicts.len()).map(Row::Conflict));
        }
        if let Some(review) = &self.review {
            all.extend((0..review.differences.len()).map(Row::Difference));
            all.push(Row::Merge);
        }
        all.push(Row::Cloud);
        for (row, shown) in [
            (Row::CloudCode, self.code.is_some()),
            (Row::CloudJoin, self.joining && !self.cloud),
            (Row::CloudDelete, self.deleting && self.cloud),
        ] {
            if shown {
                all.push(row);
            }
        }
        all.extend([Row::Export, Row::Templates, Row::Views, Row::Import]);
        if let Some(preview) = &self.preview {
            all.extend(Group::ALL.into_iter().filter(|g| preview.files.iter().any(|f| f.group == *g)).map(Row::Group));
            if !preview.programs.is_empty() {
                all.push(Row::Programs);
            }
            all.push(Row::Confirm);
        }
        all.push(Row::Restore);
        if last().is_some() {
            all.push(Row::Undo);
        }
        let query = query.to_lowercase();
        // On the General page, after the `[update]` fields; a search finds it from any page.
        if !query.is_empty() {
            all.insert(0, Row::Updates);
        }
        all.into_iter()
            .filter(|row| {
                let item = self.item(*row);
                [&item.title, &item.key, &item.description].iter().any(|t| t.to_lowercase().contains(&query))
            })
            .collect()
    }

    /// The files the import writes: those ticked that are not the same here.
    pub fn chosen(&mut self) -> Vec<Incoming> {
        let Some(preview) = self.preview.take() else { return Vec::new() };
        preview.files.into_iter().filter(|f| f.change != Change::Same && !self.skipped.contains(&f.group)).collect()
    }

    pub fn item(&self, row: Row) -> SettingItem {
        let check = |on: bool| if on { "true" } else { "false" }.to_owned();
        let (kind, title, key, value, description, options): (i32, String, String, String, String, Vec<&str>) =
            match row {
                Row::Portable => {
                    let location = gezik_config::paths::location();
                    let data = location.dirs.as_ref().map(|d| d.local.display().to_string()).unwrap_or_default();
                    let description = if location.read_only {
                        t!("A gezik-portable file next to Gezik keeps everything in this folder. It is read-only: \
                            changes are not saved. Delete that file to use this computer's settings folder again (the \
                            data stays); Export and Import move settings between the two.")
                    } else {
                        t!("A gezik-portable file next to Gezik keeps everything in this folder. Delete that file to \
                            use this computer's settings folder again (the data stays); Export and Import move \
                            settings between the two.")
                    };
                    (
                        1,
                        t!("Portable: settings are kept in {}", data),
                        "gezik-portable".to_owned(),
                        t!("On").into_owned(),
                        description.into_owned(),
                        vec![OPEN_DATA],
                    )
                }
                Row::Updates => {
                    let (last, about) = crate::update::last_check();
                    (1, t!("Updates").into_owned(), "check-updates".to_owned(), last, about, vec![CHECK_NOW])
                }
                Row::Sync => self.sync_item(),
                Row::Cloud => self.cloud_item(),
                Row::CloudJoin => (
                    2,
                    t!("Sync Code").into_owned(),
                    "cloud-sync.code".to_owned(),
                    self.join_code.clone(),
                    t!("Type or paste the code Start Syncing gave on the other computer and press Enter. This \
                        computer's settings are backed up first, then the cloud copy is used; nothing is merged.")
                    .into_owned(),
                    Vec::new(),
                ),
                Row::CloudCode => (
                    1,
                    self.code.clone().unwrap_or_default(),
                    "cloud-sync.code".to_owned(),
                    t!("Sync Code").into_owned(),
                    t!("Keep this code. It is the only way to reach your settings from another device; Gezik \
                        cannot recover it. Anyone with this code can read your settings.")
                    .into_owned(),
                    vec![COPY_CODE],
                ),
                Row::CloudDelete => (
                    1,
                    t!("Delete the cloud copy?").into_owned(),
                    "cloud-sync".to_owned(),
                    t!("Choose").into_owned(),
                    t!("Removes the encrypted copy from the server for every computer that uses this code, then \
                        stops syncing here. This computer keeps its settings.")
                    .into_owned(),
                    vec![DELETE, CANCEL],
                ),
                Row::Existing => (
                    1,
                    t!("This folder has Gezik settings already").into_owned(),
                    self.found.as_ref().map(|f| f.display().to_string()).unwrap_or_default(),
                    t!("Choose").into_owned(),
                    t!("Use them: this computer's settings are backed up to backups/ and the folder's are used. \
                        Replace them: the folder's are backed up to backups/, then this computer's are written there. \
                        Nothing is merged.")
                    .into_owned(),
                    vec![USE, REPLACE, CANCEL],
                ),
                Row::Conflict(i) => {
                    let name = self.conflicts.get(i).cloned().unwrap_or_default();
                    let description = if name.starts_with("themes/") {
                        t!("A sync service made it when two computers changed a theme at once. Review lists each \
                            key the two copies differ in and you choose which to keep; nothing is merged on its own.")
                    } else {
                        t!("A sync service made it when two computers changed settings.toml at once. Review lists \
                            each key the two copies differ in and you choose which to keep; nothing is merged on its \
                            own.")
                    };
                    (
                        1,
                        t!("Conflicting copy: {}", name),
                        name,
                        t!("Not reviewed").into_owned(),
                        description.into_owned(),
                        vec![REVIEW],
                    )
                }
                Row::Difference(i) => {
                    let review = self.review.as_ref();
                    let difference = review.and_then(|r| r.differences.get(i));
                    let take = review.and_then(|r| r.take.get(i)).copied().unwrap_or_default();
                    let not_set = || t!("(not set)").into_owned();
                    let (this, other) = difference
                        .map(|d| (d.this.clone().unwrap_or_else(not_set), d.other.clone().unwrap_or_else(not_set)))
                        .unwrap_or_default();
                    (
                        1,
                        difference.map(Difference::key).unwrap_or_default(),
                        review.map(|r| r.original.clone()).unwrap_or_default(),
                        t("", if take { OTHER_COPY } else { THIS_COPY }).into_owned(),
                        t!("This copy: {}  —  other copy: {}", this, other),
                        vec![THIS_COPY, OTHER_COPY],
                    )
                }
                Row::Merge => {
                    let review = self.review.as_ref();
                    let taken = review.map_or(0, |r| r.take.iter().filter(|t| **t).count());
                    let (copy, original) = review.map(|r| (r.copy.clone(), r.original.clone())).unwrap_or_default();
                    (
                        1,
                        t!("Merge {}", copy),
                        original.clone(),
                        tn!("{n} key from the other copy" | "{n} keys from the other copy", taken),
                        if review.is_some_and(|r| r.numbered) {
                            t!(
                                "Merge writes the keys set to Other copy above into {} (the rest stays as it is) and \
                                 leaves the copy where it is (its name may be one of yours). Cancel leaves both as \
                                 they are.",
                                original
                            )
                        } else {
                            t!(
                                "Merge writes the keys set to Other copy above into {} (the rest stays as it is) and \
                                 moves the conflicting copy to the trash. Cancel leaves both as they are.",
                                original
                            )
                        },
                        vec![MERGE, CANCEL],
                    )
                }
                Row::Export => (
                    2,
                    t!("Export Settings").into_owned(),
                    "export-settings".to_owned(),
                    self.export_to.clone(),
                    t!("Writes settings.toml and the themes (and what is ticked below) to this zip: change the path \
                        if you like and press Enter. state.toml, the tag store, the system changes, the tools and the \
                        backups stay on this computer.")
                    .into_owned(),
                    Vec::new(),
                ),
                Row::Templates => (
                    0,
                    t!("Export Templates").into_owned(),
                    "export-settings.templates".to_owned(),
                    check(!self.without_templates),
                    t!("The New > templates (at most 256 MB)").into_owned(),
                    Vec::new(),
                ),
                Row::Views => (
                    0,
                    t!("Export Folder Views").into_owned(),
                    "export-settings.views".to_owned(),
                    check(self.with_views),
                    t!("views.toml: the view each folder was left in (their paths are this computer's)").into_owned(),
                    Vec::new(),
                ),
                Row::Import => (
                    2,
                    t!("Import Settings").into_owned(),
                    "import-settings".to_owned(),
                    self.import_from.clone(),
                    t!("Type or paste the path of a zip made by Export Settings and press Enter: the rows below show \
                        what it would change, and nothing is written until you choose Import. Each file replaces the \
                        one here (nothing is merged), after a backup.")
                    .into_owned(),
                    Vec::new(),
                ),
                Row::Group(group) => self.group_item(group),
                Row::Programs => {
                    let programs = self.preview.as_ref().map(|p| p.programs.as_slice()).unwrap_or_default();
                    (
                        7,
                        t!("These run programs on this computer").into_owned(),
                        "import-settings.programs".to_owned(),
                        t!("{} in settings.toml", programs.len()),
                        t!("{}. Import only files you trust: nothing runs while importing.", programs.join("; ")),
                        Vec::new(),
                    )
                }
                Row::Confirm => self.confirm_item(),
                Row::Restore => {
                    let backups = self.backups.as_deref().unwrap_or_default();
                    let value = match (&self.backups, backups.len()) {
                        (None, _) => t!("Looking…").into_owned(),
                        (_, 0) => t!("No backups yet").into_owned(),
                        (_, n) => tn!("{n} backup" | "{n} backups", n),
                    };
                    (
                        if backups.is_empty() { 6 } else { 1 },
                        t!("Restore Backup").into_owned(),
                        "backups/".to_owned(),
                        value,
                        t!("Before each import Gezik backs up the files it replaces here (the last 10 are kept): \
                            choose one to see what it would put back, then Import.")
                        .into_owned(),
                        backups.iter().map(String::as_str).collect(),
                    )
                }
                Row::Undo => {
                    let backup = last().and_then(|u| u.backup.file_name().map(|n| n.to_string_lossy().into_owned()));
                    (
                        1,
                        t!("Undo Import").into_owned(),
                        "import-settings.undo".to_owned(),
                        t!("Imported").into_owned(),
                        t!(
                            "Puts back the files the last import replaced, byte for byte, from backups/{}, and \
                             removes those it added",
                            backup.unwrap_or_default()
                        ),
                        vec![UNDO],
                    )
                }
            };
        // A backup's name is data; the other options are labels.
        let options: Vec<SharedString> = match row {
            Row::Restore => options.into_iter().map(SharedString::from).collect(),
            _ => options.into_iter().map(|o| t("", o).as_ref().into()).collect(),
        };
        SettingItem {
            kind,
            title: title.into(),
            key: key.into(),
            description: description.into(),
            value: value.into(),
            is_default: false,
            default: SharedString::new(),
            options: ModelRc::new(VecModel::from(options)),
            place: 0,
            browse: false,
        }
    }

    /// Cloud Sync: Start or Join (not with a sync folder), or how the last round went.
    fn cloud_item(&self) -> (i32, String, String, String, String, Vec<&'static str>) {
        let (title, key) = (t!("Cloud Sync").into_owned(), "cloud-sync".to_owned());
        if !self.cloud && self.synced.is_some() {
            return (
                6,
                title,
                key,
                t!("Off").into_owned(),
                t!("Stop keeping settings in a folder first").into_owned(),
                Vec::new(),
            );
        }
        if !self.cloud {
            let description = t!(
                "Keeps settings.toml, the themes and the templates the same on your computers, with no account: \
                 Start Syncing gives a secret code, Join With a Code takes it on another computer. The server ({}) \
                 keeps only an encrypted copy it cannot read.",
                self.server
            );
            return (1, title, key, t!("Off").into_owned(), description, vec![START_CLOUD, JOIN_CLOUD]);
        }
        let mut options = vec![SYNC_NOW, SHOW_CODE, STOP_CLOUD, DELETE_CLOUD];
        if crate::cloud_sync::removed() {
            options.insert(0, START_AGAIN);
        }
        let description = t!("Settings sync when Gezik starts, a few seconds after a change and when it closes; Sync \
                              Now brings the other computers' changes in at once. This computer's own values are in \
                              settings.local.toml. Stop Syncing copies the settings back here and leaves the cloud \
                              copy; Delete from Server removes it.");
        (1, title, key, crate::cloud_sync::status(), description.into_owned(), options)
    }

    /// Keep Settings in a Folder (a path and Enter), or the sync folder in use.
    fn sync_item(&self) -> (i32, String, String, String, String, Vec<&'static str>) {
        let key = gezik_config::sync_folder::LOCATION_FILE.to_owned();
        if self.cloud {
            let title = t!("Keep Settings in a Folder").into_owned();
            return (6, title, key, t!("Off").into_owned(), t!("Stop Cloud Sync first").into_owned(), Vec::new());
        }
        let Some(folder) = &self.synced else {
            let suggest = match &self.suggest {
                Some(cloud) => format!(" {}", t!("(say, {})", cloud.join("Gezik").display())),
                None => String::new(),
            };
            return (
                2,
                t!("Keep Settings in a Folder").into_owned(),
                key,
                self.sync_to.clone(),
                t!(
                    "Type a folder in OneDrive, Dropbox, iCloud Drive or Syncthing{} and press Enter: \
                     settings.toml, the themes and the templates are kept there for every computer that uses it. \
                     State, folder views, tools, backups and the tag store stay on this computer, and so do \
                     [system] and what you mark Only on This Computer (right-click a setting).",
                    suggest
                ),
                Vec::new(),
            );
        };
        let waiting = match self.unsaved {
            0 => String::new(),
            n => format!(" {}", tn!("{n} change waits for it." | "{n} changes wait for it.", n)),
        };
        let (value, description) = if self.offline {
            (
                match self.unsaved {
                    0 => t!("Not available").into_owned(),
                    n => tn!("Not available — {n} change waits" | "Not available — {n} changes wait", n),
                },
                t!(
                    "The folder cannot be read (a drive not plugged in, the sync app not running): the last copy \
                     is used and the settings are read-only.{} Check Again looks once more.",
                    waiting
                ),
            )
        } else {
            (
                t!("On").into_owned(),
                t!("Shared by the computers that use this folder; this computer's own values are in \
                    settings.local.toml. Stop copies the folder's settings back here (after a backup) and leaves the \
                    folder as it is.")
                .into_owned(),
            )
        };
        let mut options = vec![OPEN_SYNC, STOP];
        if self.offline {
            options.insert(1, CHECK_AGAIN);
        }
        (1, t!("Settings are kept in {}", folder.display()), key, value, description, options)
    }

    /// A kind of file in the zip: a box, or "The same" when every file of it is.
    fn group_item(&self, group: Group) -> (i32, String, String, String, String, Vec<&'static str>) {
        let preview = self.preview.as_ref();
        let files: Vec<&Incoming> = preview.iter().flat_map(|p| &p.files).filter(|f| f.group == group).collect();
        let same = files.iter().filter(|f| f.change == Change::Same).count();
        let changing: Vec<String> = files
            .iter()
            .filter(|f| f.change != Change::Same)
            .map(|f| {
                let name = f.name.split_once('/').map_or(f.name.as_str(), |(_, rest)| rest);
                if f.change == Change::New { t!("{} new", name) } else { t!("{} replaces", name) }
            })
            .collect();
        let mut description = match group {
            Group::Settings => preview.map(|p| bundle::summary(&p.settings)).unwrap_or_default(),
            _ if changing.len() > 8 => t!("{} and {} more", changing[..8].join(", "), changing.len() - 8),
            _ => changing.join(", "),
        };
        if same > 0 && group != Group::Settings {
            let same = t!("{} the same here", same);
            description.push_str(&if changing.is_empty() { same } else { format!("; {same}") });
        }
        // settings.toml is a file's name, the others are words.
        let what = if group == Group::Settings { group.title().into() } else { t("", group.title()) };
        let title = t!("Import {}", what);
        let key = format!("import-settings.{}", group.title().to_lowercase().replace([' ', '.'], "-"));
        match changing.is_empty() {
            true => (6, title, key, t!("The same").into_owned(), description, Vec::new()),
            false => (0, title, key, (!self.skipped.contains(&group)).to_string(), description, Vec::new()),
        }
    }

    fn confirm_item(&self) -> (i32, String, String, String, String, Vec<&'static str>) {
        let Some(preview) = &self.preview else {
            return (6, String::new(), String::new(), String::new(), String::new(), Vec::new());
        };
        let name = preview.source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let count =
            preview.files.iter().filter(|f| f.change != Change::Same && !self.skipped.contains(&f.group)).count();
        let mut description =
            t!("The files it replaces are backed up to backups/ first; Undo Import puts them back.").into_owned();
        if !preview.left_out.is_empty() {
            let shown: Vec<&str> = preview.left_out.iter().take(5).map(String::as_str).collect();
            description.push(' ');
            description.push_str(&tn!(
                "{n} entry that may not come in is left out: {}."
                    | "{n} entries that may not come in are left out: {}.",
                preview.left_out.len(),
                shown.join(", ")
            ));
        }
        if !preview.os.is_empty() && preview.os != std::env::consts::OS {
            description.push(' ');
            description.push_str(&t!(
                "Exported on {}: paths written without a {{token}} may not be on this computer.",
                preview.os
            ));
        }
        let key = preview.source.display().to_string();
        match count {
            0 => (6, t!("Import from {}", name), key, t!("Nothing to import").into_owned(), description, Vec::new()),
            n => (
                1,
                t!("Import from {}", name),
                key,
                tn!("{n} file to write" | "{n} files to write", n),
                description,
                vec![IMPORT, CANCEL],
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use slint::Model;

    fn incoming(name: &str, change: Change) -> Incoming {
        Incoming { name: name.to_owned(), group: bundle::group_of(name).unwrap(), change, data: Vec::new() }
    }

    fn previewed() -> Backup {
        Backup {
            preview: Some(Preview {
                source: PathBuf::from("/x/gezik-settings.zip"),
                os: "plan9".to_owned(),
                files: vec![
                    incoming("settings.toml", Change::Replaces),
                    incoming("themes/nord.toml", Change::New),
                    incoming("themes/dark.toml", Change::Same),
                    incoming("templates/a.txt", Change::Same),
                ],
                left_out: vec!["../evil".to_owned()],
                settings: vec!["theme: dark → nord".to_owned()],
                programs: vec!["Command \"Wipe\": cmd /c del {in}".to_owned()],
            }),
            backups: Some(vec!["gezik-settings-2.zip".to_owned()]),
            ..Backup::default()
        }
    }

    #[test]
    fn a_preview_shows_its_files_its_programs_and_a_choice() {
        let mut backup = previewed();
        let rows = backup.rows("");
        assert_eq!(
            rows,
            [
                Row::Sync,
                Row::Cloud,
                Row::Export,
                Row::Templates,
                Row::Views,
                Row::Import,
                Row::Group(Group::Settings),
                Row::Group(Group::Themes),
                Row::Group(Group::Templates),
                Row::Programs,
                Row::Confirm,
                Row::Restore,
            ]
        );
        let settings = backup.item(Row::Group(Group::Settings));
        assert_eq!((settings.kind, settings.value.as_str()), (0, "true"));
        assert_eq!(settings.description, "1 setting changes: theme: dark → nord");
        assert_eq!(backup.item(Row::Group(Group::Themes)).description, "nord.toml new; 1 the same here");
        assert_eq!(backup.item(Row::Group(Group::Templates)).kind, 6, "all the same: nothing to tick");
        let programs = backup.item(Row::Programs);
        assert_eq!(programs.kind, 7, "the red row");
        assert!(programs.description.starts_with("Command \"Wipe\": cmd /c del {in}. Import only files you trust"));
        let confirm = backup.item(Row::Confirm);
        assert_eq!((confirm.kind, confirm.value.as_str()), (1, "2 files to write"));
        assert!(confirm.description.contains("1 entry that may not come in is left out: ../evil."));
        assert!(confirm.description.contains("Exported on plan9"));

        backup.skipped.push(Group::Themes);
        assert_eq!(backup.item(Row::Confirm).value, "1 file to write");
        let chosen: Vec<String> = backup.chosen().into_iter().map(|f| f.name).collect();
        assert_eq!(chosen, ["settings.toml"], "unticked and the same are not written");
        assert!(backup.preview.is_none());
        assert_eq!(backup.rows("restore"), [Row::Restore]);
    }

    #[test]
    fn the_cloud_rows_follow_its_state_and_the_sync_folder() {
        let mut backup = Backup { server: "https://sync.example.com".to_owned(), ..Backup::default() };
        let cloud = backup.item(Row::Cloud);
        assert_eq!((cloud.kind, cloud.value.as_str()), (1, "Off"));
        assert!(cloud.description.contains("https://sync.example.com"));
        let options: Vec<String> = cloud.options.iter().map(|o| o.to_string()).collect();
        assert_eq!(options, [START_CLOUD, JOIN_CLOUD]);
        backup.joining = true;
        assert_eq!(backup.rows("")[..3], [Row::Sync, Row::Cloud, Row::CloudJoin]);
        // A sync folder in use: no Start or Join, and why.
        backup.synced = Some(PathBuf::from("/u/Dropbox/Gezik"));
        let cloud = backup.item(Row::Cloud);
        assert_eq!((cloud.kind, cloud.description.as_str()), (6, "Stop keeping settings in a folder first"));
        // On: the folder row says why it is off, the cloud row has its buttons.
        (backup.cloud, backup.joining, backup.deleting) = (true, false, true);
        backup.code = Some("7KQ2M-X9D4R-AAAAA-BBBBB-CCCCC".to_owned());
        assert_eq!(backup.item(Row::Sync).kind, 6);
        let options: Vec<String> = backup.item(Row::Cloud).options.iter().map(|o| o.to_string()).collect();
        assert_eq!(options[..], [SYNC_NOW, SHOW_CODE, STOP_CLOUD, DELETE_CLOUD]);
        assert_eq!(backup.rows("")[1..4], [Row::Cloud, Row::CloudCode, Row::CloudDelete]);
        assert!(backup.item(Row::CloudCode).description.starts_with("Keep this code."));
    }

    #[test]
    fn the_export_boxes_choose_its_files() {
        let mut backup = Backup::default();
        assert_eq!(backup.export_groups(), [Group::Settings, Group::Themes, Group::Templates]);
        (backup.without_templates, backup.with_views) = (true, true);
        assert_eq!(backup.export_groups(), [Group::Settings, Group::Themes, Group::Views]);
        assert_eq!(backup.item(Row::Templates).value, "false");
        assert_eq!(backup.item(Row::Restore).value, "Looking…");
    }

    #[test]
    fn the_sync_rows_follow_the_folder_its_copies_and_a_review() {
        let mut backup = Backup { suggest: Some(PathBuf::from("/u/Dropbox")), ..Backup::default() };
        assert_eq!(backup.rows("")[0], Row::Sync);
        let sync = backup.item(Row::Sync);
        assert_eq!((sync.kind, sync.title.as_str()), (2, "Keep Settings in a Folder"));
        assert!(sync.description.contains(&PathBuf::from("/u/Dropbox").join("Gezik").display().to_string()));
        backup.found = Some(PathBuf::from("/u/Dropbox/Gezik"));
        assert_eq!(backup.rows("")[..2], [Row::Sync, Row::Existing]);
        let options: Vec<String> = backup.item(Row::Existing).options.iter().map(|o| o.to_string()).collect();
        assert_eq!(options, [USE, REPLACE, "Cancel"]);

        backup.found = None;
        backup.synced = Some(PathBuf::from("/u/Dropbox/Gezik"));
        backup.conflicts = vec!["settings (1).toml".to_owned()];
        let sync = backup.item(Row::Sync);
        assert_eq!((sync.kind, sync.value.as_str()), (1, "On"));
        assert!(!sync.options.iter().any(|o| o == CHECK_AGAIN));
        (backup.offline, backup.unsaved) = (true, 2);
        let sync = backup.item(Row::Sync);
        assert_eq!(sync.value, "Not available — 2 changes wait");
        assert!(sync.options.iter().any(|o| o == CHECK_AGAIN) && sync.description.contains("2 changes wait"));
        assert_eq!(backup.rows("")[..2], [Row::Sync, Row::Conflict(0)]);
        assert_eq!(backup.item(Row::Conflict(0)).title, "Conflicting copy: settings (1).toml");

        let differences = gezik_config::sync_folder::differences(
            "theme = \"nord\"
",
            "theme = \"dark\"
",
        )
        .unwrap();
        backup.review = Some(Review {
            copy: "settings (1).toml".to_owned(),
            original: "settings.toml".to_owned(),
            other: String::new(),
            take: vec![false; differences.len()],
            differences,
            numbered: true,
        });
        assert_eq!(backup.rows("")[..4], [Row::Sync, Row::Conflict(0), Row::Difference(0), Row::Merge]);
        let key = backup.item(Row::Difference(0));
        assert_eq!((key.title.as_str(), key.value.as_str()), ("theme", THIS_COPY));
        assert_eq!(key.description, "This copy: nord  —  other copy: dark");
        assert_eq!(backup.item(Row::Merge).value, "0 keys from the other copy");
        backup.review.as_mut().unwrap().take[0] = true;
        assert_eq!(backup.item(Row::Difference(0)).value, OTHER_COPY);
        assert_eq!(backup.item(Row::Merge).value, "1 key from the other copy");
    }
}
