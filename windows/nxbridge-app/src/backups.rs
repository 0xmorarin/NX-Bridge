//! The part of the window with the backups.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use eframe::egui;
use nxbridge::{Settings, Texts, default_name};
use nxbridge_backup::{Damage, Environment, Folders, Kind, Manifest, check, local_time};

use crate::folder_dialog::choose_folder;
#[cfg(feature = "restoring")]
use crate::restore::Restores;

const REFRESH: Duration = Duration::from_secs(5);
/// So many are found without searching.
const FEW: usize = 5;

/// A backup in the list.
#[derive(Clone, PartialEq)]
struct Listed {
    folder: PathBuf,
    /// `None` if its description is damaged.
    about: Option<About>,
}

/// What the list shows of a [`Manifest`].
#[derive(Clone, PartialEq)]
struct About {
    #[cfg(feature = "restoring")]
    id: nxbridge_core::tls::Fingerprint,
    console: String,
    time: String,
    title: u64,
    kind: Kind,
    user: u128,
    environment: Environment,
    len: u64,
}

#[derive(Clone)]
enum Check {
    Running,
    Done(Arc<Result<Manifest, Damage>>),
}

#[derive(Default)]
struct State {
    root: PathBuf,
    is_chosen: bool,
    list: Vec<Listed>,
    checks: HashMap<PathBuf, Check>,
    /// What the user looks for.
    search: String,
    /// The backup that the user is asked about.
    deleting: Option<PathBuf>,
    is_choosing: bool,
    problem: Option<io::Error>,
}

pub struct Backups {
    settings: Arc<Settings>,
    state: Arc<Mutex<State>>,
    #[cfg(feature = "restoring")]
    restores: Restores,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn about(settings: &Settings, manifest: &Manifest) -> About {
    let save = &manifest.save;
    About {
        #[cfg(feature = "restoring")]
        id: save.console,
        console: settings.name(save.console).ok().flatten().unwrap_or_else(|| default_name(save.console)),
        time: local_time(manifest.created).unwrap_or_default().replace('.', ":"),
        title: save.title,
        kind: save.kind,
        user: save.user,
        environment: save.environment,
        len: manifest.len(),
    }
}

fn refresh(settings: &Settings, state: &Mutex<State>) -> bool {
    let Ok((root, is_chosen)) = settings.backup_folder() else { return false };
    let found = Folders::new(root.clone()).list().unwrap_or_default();
    let list: Vec<_> = found
        .into_iter()
        .map(|b| Listed { folder: b.folder, about: b.content.ok().map(|m| about(settings, &m)) })
        .collect();
    let mut state = lock(state);
    let is_new = (&state.root, state.is_chosen, &state.list) != (&root, is_chosen, &list);
    (state.root, state.is_chosen, state.list) = (root, is_chosen, list);
    is_new
}

pub fn size(len: u64) -> String {
    match len as f64 {
        n if n < 1e6 => format!("{:.0} KB", (n / 1e3).ceil()),
        n if n < 1e9 => format!("{:.1} MB", n / 1e6),
        n => format!("{:.1} GB", n / 1e9),
    }
}

/// Whose data it is. Of the user's id, a part is enough to tell a few users apart.
pub fn kind(texts: &Texts, kind: Kind, user: u128) -> String {
    let text = texts.get(match kind {
        Kind::Account => "kind_account",
        Kind::Device => "kind_device",
        Kind::Bcat => "kind_bcat",
        Kind::Cache | Kind::CacheOnSd => "kind_cache",
    });
    if user == 0 { text.into() } else { format!("{text} {:08X}", user as u32) }
}

pub fn environment(environment: Environment) -> String {
    match environment {
        Environment::SysMmc => "sysMMC".into(),
        Environment::EmuMmc(None) => "emuMMC (?)".into(),
        Environment::EmuMmc(Some(id)) => format!("emuMMC {:04X}", id >> 48),
    }
}

fn describe(texts: &Texts, about: &About) -> String {
    let (kind, environment) = (kind(texts, about.kind, about.user), environment(about.environment));
    let title = texts.with("title_id", &format!("{:016X}", about.title));
    format!("{title}\n{kind} · {} · {environment} · {}", about.console, size(about.len))
}

/// Others are refused in any case.
#[cfg(feature = "restoring")]
fn is_restorable(about: &About) -> bool {
    about.environment == Environment::SysMmc && matches!(about.kind, Kind::Account | Kind::Device)
}

/// Whether everything that the user looks for is in the text about a backup. One
/// with a damaged description is always shown, as nobody knows what it is.
fn is_wanted(texts: &Texts, backup: &Listed, search: &str) -> bool {
    let Some(about) = &backup.about else { return true };
    let text = format!("{}\n{}", about.time, describe(texts, about)).to_lowercase();
    search.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

fn damage(texts: &Texts, damage: &Damage) -> String {
    let what = match damage {
        Damage::Manifest => texts.get("damage_manifest").into(),
        Damage::Missing(path) => texts.with("damage_missing", path),
        Damage::Different(path) => texts.with("damage_different", path),
        Damage::Extra(path) => texts.with("damage_extra", &path.display().to_string()),
        Damage::Local(e) => return texts.with("problem", &e.to_string()),
    };
    texts.with("check_bad", &what)
}

impl Backups {
    pub fn new(settings: Arc<Settings>, context: &egui::Context) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let (s, to, ctx) = (settings.clone(), state.clone(), context.clone());
        // The folder can be on a slow drive, which must not stop the window.
        thread::spawn(move || {
            loop {
                if refresh(&s, &to) {
                    ctx.request_repaint();
                }
                thread::sleep(REFRESH);
            }
        });
        Self {
            settings,
            state,
            #[cfg(feature = "restoring")]
            restores: Restores::default(),
        }
    }

    /// Everything shown that is not from the [`Texts`].
    pub fn names(&self) -> String {
        let state = lock(&self.state);
        let mut text = format!("{}{}", state.root.display(), state.search);
        text.extend(state.list.iter().filter_map(|b| b.about.as_ref()).map(|a| a.console.as_str()));
        for result in state.checks.values() {
            let Check::Done(result) = result else { continue };
            match &**result {
                Err(Damage::Missing(path) | Damage::Different(path)) => text += path,
                Err(Damage::Extra(path)) => text += &path.to_string_lossy(),
                _ => {}
            }
        }
        text
    }

    pub fn take_problem(&self) -> Option<io::Error> {
        lock(&self.state).problem.take()
    }

    /// Returns whether there was anything to show. If backups `can_be_made`, there
    /// is, so that their folder can be chosen before the first one.
    pub fn show(&self, ui: &mut egui::Ui, texts: &Texts, can_be_made: bool) -> bool {
        let mut state = lock(&self.state);
        if state.list.is_empty() && !state.is_chosen && !can_be_made {
            return false;
        }
        ui.heading(texts.get("backups"));
        ui.horizontal_wrapped(|ui| {
            ui.label(texts.with("backup_folder", &state.root.display().to_string()));
            let button = egui::Button::new(texts.get("change_folder"));
            if ui.add_enabled(!state.is_choosing, button).clicked() {
                state.is_choosing = true;
                self.choose(texts.get("backups"), ui.ctx().clone());
            }
        });
        #[cfg(feature = "restoring")]
        let (is_hinted, hint) = (|a: &About| !is_restorable(a), "restorable_hint");
        #[cfg(not(feature = "restoring"))]
        let (is_hinted, hint) = (|_: &About| true, "not_restorable");
        if state.list.iter().filter_map(|b| b.about.as_ref()).any(is_hinted) {
            ui.label(texts.get(hint));
        }
        let State { list, checks, search, deleting, problem, .. } = &mut *state;
        if list.len() > FEW {
            ui.horizontal(|ui| {
                let label = ui.label(texts.get("search"));
                ui.text_edit_singleline(search).labelled_by(label.id);
            });
        } else {
            search.clear();
        }
        let is_shown = |b: &&Listed| is_wanted(texts, b, search);
        for backup in list.iter().filter(is_shown) {
            ui.push_id(&backup.folder, |ui| {
                ui.group(|ui| {
                    ui.set_width(ui.available_width());
                    let result = checks.get(&backup.folder).cloned();
                    match self.show_backup(ui, texts, backup, result) {
                        Some(Action::Check) => {
                            checks.insert(backup.folder.clone(), Check::Running);
                            self.check(backup.folder.clone(), ui.ctx().clone());
                        }
                        Some(Action::Delete) => *deleting = Some(backup.folder.clone()),
                        Some(Action::Open) => *problem = crate::open(&backup.folder).err(),
                        None => {}
                    }
                    #[cfg(feature = "restoring")]
                    self.restores.show(ui, texts, &backup.folder);
                    if deleting.as_ref() != Some(&backup.folder) {
                        return;
                    }
                    ui.label(texts.get("delete_question"));
                    ui.horizontal(|ui| {
                        // First, so that it is not hit by clicking twice.
                        if ui.button(texts.get("cancel")).clicked() {
                            *deleting = None;
                        }
                        if ui.button(texts.get("delete")).clicked() {
                            *deleting = None;
                            self.delete(backup.folder.clone(), ui.ctx().clone());
                        }
                    });
                });
            });
        }
        true
    }

    fn show_backup(
        &self,
        ui: &mut egui::Ui,
        texts: &Texts,
        backup: &Listed,
        result: Option<Check>,
    ) -> Option<Action> {
        let mut action = None;
        let name = backup.folder.file_name().unwrap_or_default().to_string_lossy();
        ui.horizontal_wrapped(|ui| {
            ui.strong(backup.about.as_ref().map_or(&*name, |a| &a.time));
            if ui.button(texts.get("open")).clicked() {
                action = Some(Action::Open);
            }
            let button = egui::Button::new(texts.get("check"));
            if ui.add_enabled(!matches!(result, Some(Check::Running)), button).clicked() {
                action = Some(Action::Check);
            }
            #[cfg(feature = "restoring")]
            if let Some(about) = backup.about.as_ref().filter(|a| is_restorable(a)) {
                self.restores.show_button(ui, texts, &backup.folder, about.id);
            }
            #[cfg(feature = "restoring")]
            let is_used = self.restores.is_running(&backup.folder);
            #[cfg(not(feature = "restoring"))]
            let is_used = false;
            if ui.add_enabled(!is_used, egui::Button::new(texts.get("delete"))).clicked() {
                action = Some(Action::Delete);
            }
        });
        let error = ui.visuals().error_fg_color;
        match &backup.about {
            Some(about) => drop(ui.label(describe(texts, about))),
            None => drop(ui.colored_label(error, damage(texts, &Damage::Manifest))),
        }
        match result {
            Some(Check::Running) => drop(ui.label(texts.get("checking"))),
            Some(Check::Done(result)) => match &*result {
                Ok(_) => drop(ui.label(texts.get("check_good"))),
                // Shown above already.
                Err(Damage::Manifest) if backup.about.is_none() => {}
                Err(why) => drop(ui.colored_label(error, damage(texts, why))),
            },
            None => {}
        }
        action
    }

    fn check(&self, folder: PathBuf, context: egui::Context) {
        let state = self.state.clone();
        thread::spawn(move || {
            let result = Check::Done(Arc::new(check(&folder)));
            lock(&state).checks.insert(folder, result);
            context.request_repaint();
        });
    }

    fn delete(&self, backup: PathBuf, context: egui::Context) {
        let (settings, state) = (self.settings.clone(), self.state.clone());
        thread::spawn(move || {
            let root = lock(&state).root.clone();
            let result = Folders::new(root).delete(&backup);
            refresh(&settings, &state);
            let mut state = lock(&state);
            state.checks.remove(&backup);
            state.problem = result.err();
            context.request_repaint();
        });
    }

    fn choose(&self, title: &'static str, context: egui::Context) {
        let (settings, state) = (self.settings.clone(), self.state.clone());
        thread::spawn(move || {
            let result = choose_folder(title).map_or(Ok(()), |folder| settings.set_backup_folder(&folder));
            refresh(&settings, &state);
            let mut state = lock(&state);
            state.is_choosing = false;
            state.problem = result.err();
            context.request_repaint();
        });
    }
}

enum Action {
    Open,
    Check,
    Delete,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_are_found_by_what_is_shown_of_them() {
        let texts = Texts::for_names(["en"]);
        let about = About {
            #[cfg(feature = "restoring")]
            id: nxbridge_core::tls::Fingerprint([1; 32]),
            console: "Living room".into(),
            time: "2026-12-29 08:15:00".into(),
            title: 0xABC0,
            kind: Kind::Account,
            user: 7,
            environment: Environment::SysMmc,
            len: 1,
        };
        let mut backup = Listed { folder: PathBuf::new(), about: Some(about) };
        for search in ["", " ", "abc0", "2026-12-29", "living SYSMMC", "room 08:15"] {
            assert!(is_wanted(&texts, &backup, search), "{search}");
        }
        for search in ["abc1", "2026-12-30", "living emummc"] {
            assert!(!is_wanted(&texts, &backup, search), "{search}");
        }
        backup.about = None;
        assert!(is_wanted(&texts, &backup, "abc1"));
    }

    #[test]
    fn the_folder_can_be_chosen_before_the_first_backup() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(Settings::open_in(dir.path().into()).unwrap());
        let backups = Backups {
            settings,
            state: Arc::default(),
            #[cfg(feature = "restoring")]
            restores: Restores::default(),
        };
        let texts = Texts::for_names(["en"]);
        for can_be_made in [false, true] {
            let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
                assert_eq!(backups.show(ui, &texts, can_be_made), can_be_made);
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(
            [0, 1, 999_999, 1_000_000, 2_500_000_000].map(size),
            ["0 KB", "1 KB", "1000 KB", "1.0 MB", "2.5 GB"]
        );
    }

    #[test]
    fn damage_is_described_in_every_language() {
        for (code, ..) in &nxbridge::LANGUAGES {
            let texts = Texts::for_names([*code]);
            assert!(damage(&texts, &Damage::Missing("/save".into())).contains("/save"), "{code}");
            assert!(damage(&texts, &Damage::Extra("x".into())).contains('x'), "{code}");
            assert!(!damage(&texts, &Damage::Manifest).contains("{}"), "{code}");
        }
    }
}
