//! The part of a backup that puts it back into the save on the console.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use eframe::egui;
use nxbridge::{BackupClient, SaveProblem, Texts};
use nxbridge_core::tls::Fingerprint;

use crate::backups::size;
use crate::saves;

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    /// The user is asked, and whether to back up first.
    Asking(Fingerprint, bool),
    /// Bytes sent, and their total. None are sent during the backup before.
    Running(u64, u64),
    /// Whether the save was different.
    Done(Result<bool, SaveProblem>),
}

type All = Mutex<HashMap<PathBuf, Phase>>;

/// What the user does with each backup.
#[derive(Default)]
pub struct Restores {
    all: Arc<All>,
}

fn lock(all: &All) -> MutexGuard<'_, HashMap<PathBuf, Phase>> {
    all.lock().unwrap_or_else(PoisonError::into_inner)
}

fn describe(texts: &Texts, result: &Result<bool, SaveProblem>) -> String {
    match result {
        Ok(true) => texts.get("save_restored").into(),
        Ok(false) => texts.get("save_same").into(),
        Err(SaveProblem::Unknown) => texts.get("restore_unclear").into(),
        Err(why) => texts.with("not_restored", &saves::problem(texts, why)),
    }
}

impl Restores {
    pub fn is_running(&self, backup: &Path) -> bool {
        matches!(lock(&self.all).get(backup), Some(Phase::Running(..)))
    }

    pub fn show_button(&self, ui: &mut egui::Ui, texts: &Texts, backup: &Path, console: Fingerprint) {
        let button = egui::Button::new(texts.get("save_restore"));
        if ui.add_enabled(!self.is_running(backup), button).clicked() {
            lock(&self.all).insert(backup.into(), Phase::Asking(console, true));
        }
    }

    pub fn show(&self, ui: &mut egui::Ui, texts: &Texts, backup: &Path) {
        let Some(phase) = lock(&self.all).get(backup).cloned() else { return };
        let error = ui.visuals().error_fg_color;
        match phase {
            Phase::Asking(console, mut is_backed_up) => {
                ui.label(texts.get("restore_question"));
                if ui.checkbox(&mut is_backed_up, texts.get("restore_keep")).changed() {
                    lock(&self.all).insert(backup.into(), Phase::Asking(console, is_backed_up));
                }
                if !is_backed_up {
                    ui.colored_label(error, texts.get("restore_lost"));
                }
                ui.horizontal(|ui| {
                    // First, so that it is not hit by clicking twice.
                    if ui.button(texts.get("cancel")).clicked() {
                        lock(&self.all).remove(backup);
                    }
                    if ui.button(texts.get("save_restore")).clicked() {
                        self.start(backup.into(), console, is_backed_up, ui.ctx().clone());
                    }
                });
            }
            Phase::Running(done, total) => {
                ui.label(texts.get("restoring"));
                let part = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                let bar = egui::ProgressBar::new(part);
                ui.add(if total == 0 { bar } else { bar.text(format!("{} / {}", size(done), size(total))) });
            }
            Phase::Done(result) => {
                let color = if result.is_ok() { ui.visuals().text_color() } else { error };
                ui.colored_label(color, describe(texts, &result));
            }
        }
    }

    fn start(&self, backup: PathBuf, console: Fingerprint, is_backed_up: bool, context: egui::Context) {
        lock(&self.all).insert(backup.clone(), Phase::Running(0, 0));
        let all = self.all.clone();
        thread::spawn(move || {
            let set = |phase| {
                lock(&all).insert(backup.clone(), phase);
                context.request_repaint();
            };
            let progress = |done, total| set(Phase::Running(done, total));
            let result = BackupClient::default().restore_save(console, &backup, is_backed_up, progress);
            set(Phase::Done(result));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_before_is_made_unless_the_user_says_otherwise() {
        let restores = Restores::default();
        let (texts, folder) = (Texts::for_names(["en"]), Path::new("x"));
        let context = egui::Context::default();
        // A click takes a press and a release, each seen in a frame of its own.
        let click = |at| {
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
                let input = egui::RawInput { events, ..Default::default() };
                let mut output = context.run_ui(input, |ui| {
                    restores.show_button(ui, &texts, folder, Fingerprint([1; 32]));
                });
                output.textures_delta.clear();
            }
        };
        assert!(!restores.is_running(folder));
        click(egui::pos2(5.0, 5.0));
        click(egui::pos2(12.0, 12.0));
        assert_eq!(lock(&restores.all).get(folder), Some(&Phase::Asking(Fingerprint([1; 32]), true)));
    }

    #[test]
    fn results_are_described_in_every_language() {
        for (code, ..) in &nxbridge::LANGUAGES {
            let texts = Texts::for_names([*code]);
            let results =
                [Ok(true), Ok(false), Err(SaveProblem::Unknown), Err(SaveProblem::Other("why".into()))];
            let mut all: Vec<_> = results.iter().map(|r| describe(&texts, r)).collect();
            assert!(all.iter().all(|t| !t.contains("{}")) && all[3].contains("why"), "{code}");
            // Only this one says that nothing was changed.
            assert!(!all[2].contains(&*texts.with("not_restored", "")), "{code}");
            all.dedup();
            assert_eq!(all.len(), 4, "{code}");
        }
    }
}
