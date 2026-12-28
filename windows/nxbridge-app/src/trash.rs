//! The part of a console with its trash.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use eframe::egui;
use nxbridge::{BackupClient, SaveProblem, Texts};
use nxbridge_backup::local_time;
use nxbridge_core::TrashItem;
use nxbridge_core::tls::Fingerprint;

use crate::backups::size;
use crate::saves;

/// What came of the last thing that was done.
type Outcome = Result<String, SaveProblem>;

#[derive(Default)]
struct Console {
    is_shown: bool,
    /// `None` until the console has answered.
    list: Option<Result<Vec<TrashItem>, SaveProblem>>,
    /// Nothing else can be started meanwhile.
    is_busy: bool,
    /// The item that the user is asked about.
    deleting: Option<u64>,
    outcome: Option<Outcome>,
}

type Consoles = Mutex<HashMap<Fingerprint, Console>>;

#[derive(Default)]
pub struct Trash {
    consoles: Arc<Consoles>,
}

enum Action {
    Restore(u64, String),
    Purge(u64),
}

fn lock(consoles: &Consoles) -> MutexGuard<'_, HashMap<Fingerprint, Console>> {
    consoles.lock().unwrap_or_else(PoisonError::into_inner)
}

fn problem(texts: &Texts, problem: &SaveProblem) -> String {
    match problem {
        SaveProblem::NotFound => texts.get("trash_gone").into(),
        problem => saves::problem(texts, problem),
    }
}

/// A place that is free, for items that cannot go back to where they were.
fn top_place(item: &TrashItem) -> String {
    let name = item.path.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("item");
    // The name could be as long as possible already.
    let name: String = name.chars().rev().take(100).collect::<Vec<_>>().into_iter().rev().collect();
    format!("/restored-{:x} {name}", item.id)
}

impl Trash {
    /// Everything shown that is not from the [`Texts`].
    pub fn names(&self) -> String {
        let consoles = lock(&self.consoles);
        let lists = consoles.values().filter_map(|c| c.list.as_ref()?.as_ref().ok());
        lists.flatten().filter_map(|item| item.path.as_deref()).collect()
    }

    /// Does something with the trash, and looks at it again.
    fn start(&self, id: Fingerprint, action: Option<Action>, context: &egui::Context) {
        let (consoles, context) = (self.consoles.clone(), context.clone());
        thread::spawn(move || {
            let client = BackupClient::default();
            let outcome = action.map(|action| match action {
                Action::Restore(item, path) => client.restore(id, item, &path).map(|()| path),
                Action::Purge(item) => client.purge(id, item).map(|()| String::new()),
            });
            let list = client.trash(id).map(|mut items| {
                items.sort_by_key(|item| Reverse((item.removed, item.id)));
                items
            });
            {
                let mut consoles = lock(&consoles);
                let console = consoles.entry(id).or_default();
                (console.list, console.outcome, console.is_busy) = (Some(list), outcome, false);
            }
            context.request_repaint();
        });
    }

    pub fn show(&self, ui: &mut egui::Ui, texts: &Texts, id: Fingerprint) {
        let mut consoles = lock(&self.consoles);
        let console = consoles.entry(id).or_default();
        if ui.selectable_label(console.is_shown, texts.get("trash")).clicked() {
            console.is_shown = !console.is_shown;
            if console.is_shown && !console.is_busy {
                (console.list, console.outcome, console.deleting) = (None, None, None);
                console.is_busy = true;
                self.start(id, None, ui.ctx());
            }
        }
        if !console.is_shown {
            return;
        }
        if console.is_busy {
            ui.spinner();
        }
        let error = ui.visuals().error_fg_color;
        match &console.outcome {
            Some(Ok(path)) if !path.is_empty() => drop(ui.label(texts.with("restore_done", path))),
            Some(Err(why)) => drop(ui.colored_label(error, problem(texts, why))),
            _ => {}
        }
        let items = match &console.list {
            None => return,
            Some(Err(why)) => {
                ui.colored_label(error, problem(texts, why));
                return;
            }
            Some(Ok(items)) => items,
        };
        ui.label(texts.get(if items.is_empty() { "trash_empty" } else { "trash_hint" }));
        let (deleting, is_busy, mut action) = (&mut console.deleting, console.is_busy, None);
        egui::ScrollArea::vertical().id_salt((id.0, "trash")).max_height(260.0).show(ui, |ui| {
            for item in items {
                ui.push_id(item.id, |ui| {
                    ui.add_enabled_ui(!is_busy, |ui| {
                        action = show_item(ui, texts, item, deleting).or(action.take());
                    });
                });
            }
        });
        if action.is_some() {
            (console.is_busy, console.outcome) = (true, None);
            self.start(id, action, ui.ctx());
        }
    }
}

fn show_item(
    ui: &mut egui::Ui,
    texts: &Texts,
    item: &TrashItem,
    deleting: &mut Option<u64>,
) -> Option<Action> {
    let mut action = None;
    ui.strong(item.path.as_deref().unwrap_or(texts.get("trash_unknown")));
    let mut about = Vec::new();
    if item.removed != 0 {
        about.extend(local_time(item.removed).map(|t| t.replace('.', ":")));
    }
    if !item.is_dir {
        about.push(size(item.len));
    }
    if item.replaced {
        about.push(texts.get("trash_replaced").into());
    }
    ui.label(about.join(" · "));
    if item.is_partial {
        ui.colored_label(ui.visuals().error_fg_color, texts.get("trash_partial"));
    }
    if item.is_unclear {
        // It may be whole, so nothing is offered that could make it worse.
        ui.colored_label(ui.visuals().error_fg_color, texts.get("trash_unclear"));
        return None;
    }
    if *deleting == Some(item.id) {
        ui.label(texts.get("trash_question"));
        ui.horizontal(|ui| {
            // First, so that it is not hit by clicking twice.
            if ui.button(texts.get("cancel")).clicked() {
                *deleting = None;
            }
            if ui.button(texts.get("delete")).clicked() {
                *deleting = None;
                action = Some(Action::Purge(item.id));
            }
        });
        return action;
    }
    ui.horizontal_wrapped(|ui| {
        if !item.is_partial {
            if let Some(path) = &item.path
                && ui.button(texts.get("restore")).clicked()
            {
                action = Some(Action::Restore(item.id, path.clone()));
            }
            if ui.button(texts.get("restore_top")).clicked() {
                action = Some(Action::Restore(item.id, top_place(item)));
            }
        }
        if ui.button(texts.get("delete")).clicked() {
            *deleting = Some(item.id);
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: Option<&str>, is_partial: bool) -> TrashItem {
        let path = path.map(Into::into);
        TrashItem {
            id: 0x1f,
            path,
            replaced: true,
            is_dir: false,
            is_partial,
            is_unclear: false,
            len: 5,
            removed: 1_700_000_000,
        }
    }

    /// Everything that is written in the window.
    fn texts_of(items: Vec<TrashItem>, deleting: Option<u64>) -> String {
        let id = Fingerprint([1; 32]);
        let trash = Trash::default();
        let console = Console { is_shown: true, list: Some(Ok(items)), deleting, ..Console::default() };
        lock(&trash.consoles).insert(id, console);
        let texts = Texts::for_names(["en"]);
        let mut output =
            egui::Context::default().run_ui(egui::RawInput::default(), |ui| trash.show(ui, &texts, id));
        output.textures_delta.clear();
        let mut all = String::new();
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                all += text.galley.text();
                all += "\n";
            }
        }
        all
    }

    #[test]
    fn trash_that_is_partly_deleted_cannot_be_restored() {
        let whole = texts_of(vec![item(Some("/a/b.txt"), false)], None);
        assert!(whole.contains("/a/b.txt") && whole.contains("Restore\n"), "{whole}");
        let partial = texts_of(vec![item(Some("/a/b.txt"), true)], None);
        assert!(!partial.contains("Restore") && partial.contains("interrupted"), "{partial}");
        assert!(partial.contains("Delete\n"), "{partial}");
    }

    #[test]
    fn trash_that_could_not_be_read_is_shown_but_left_alone() {
        for deleting in [None, Some(0x1f)] {
            let unclear = TrashItem { is_unclear: true, ..item(Some("/a/b.txt"), false) };
            let shown = texts_of(vec![unclear], deleting);
            assert!(shown.contains("/a/b.txt") && shown.contains("could not read"), "{shown}");
            assert!(!shown.contains("Restore") && !shown.contains("Delete\n"), "{shown}");
        }
    }

    #[test]
    fn trash_from_an_unknown_place_can_be_saved() {
        let shown = texts_of(vec![item(None, false)], None);
        assert!(!shown.contains("Restore\n") && shown.contains("Restore to the top folder"), "{shown}");
        assert_eq!(top_place(&item(None, false)), "/restored-1f item");
        let long = "あ".repeat(255);
        assert_eq!(top_place(&item(Some(&format!("/a/{long}")), false)).chars().count(), 113);
    }

    #[test]
    fn trash_is_deleted_only_after_a_question() {
        let shown = texts_of(vec![item(Some("/a"), false)], Some(0x1f));
        assert!(shown.contains("cannot be undone") && shown.contains("Cancel"), "{shown}");
    }
}
