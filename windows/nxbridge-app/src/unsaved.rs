//! What programs changed through the drive, but the console did not store, or did
//! not confirm.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use eframe::egui;
use nxbridge::{Settings, Task, Texts, Unsaved as One, UnsavedFiles, default_name, describe_unsaved};

use crate::REFRESH;

#[derive(Default)]
struct State {
    list: Vec<One>,
    /// Why there may be more.
    problem: Option<String>,
    /// The one that the user is asked about.
    deleting: Option<One>,
}

pub struct Unsaved {
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Unsaved {
    pub fn new(context: &egui::Context) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let (to, context) = (state.clone(), context.clone());
        thread::spawn(move || {
            loop {
                let (list, result) = match UnsavedFiles::open() {
                    Ok(all) => all.list(),
                    Err(e) => (Vec::new(), Err(e)),
                };
                let problem = result.err().map(|e| e.to_string());
                let mut state = lock(&to);
                if state.list != list || state.problem != problem {
                    (state.list, state.problem) = (list, problem);
                    drop(state);
                    context.request_repaint();
                } else {
                    drop(state);
                }
                thread::sleep(REFRESH);
            }
        });
        Self { state }
    }

    /// Everything shown that is not from the [`Texts`].
    pub fn names(&self) -> String {
        let state = lock(&self.state);
        let mut names = state.problem.clone().unwrap_or_default();
        for one in &state.list {
            names += &one.path;
            if let Task::Move { to } = &one.what {
                names += to;
            }
        }
        names
    }

    /// Shows nothing if everything was stored. Fails if something the user asked
    /// for cannot be done.
    pub fn show(&self, ui: &mut egui::Ui, texts: &Texts, settings: &Settings) -> io::Result<()> {
        let mut state = lock(&self.state);
        let State { list, problem, deleting } = &mut *state;
        if list.is_empty() && problem.is_none() {
            return Ok(());
        }
        let (mut opened, mut deleted): (Option<PathBuf>, Option<One>) = (None, None);
        ui.heading(texts.get("unsaved"));
        if let Some(problem) = problem {
            ui.colored_label(ui.visuals().error_fg_color, texts.with("problem", problem));
        }
        if !list.is_empty() {
            ui.label(texts.get("unsaved_hint"));
        }
        egui::ScrollArea::vertical().id_salt("unsaved").max_height(260.0).show(ui, |ui| {
            for (i, one) in list.iter().enumerate() {
                ui.push_id(i, |ui| {
                    ui.strong(&one.path);
                    if let Some(console) = one.console {
                        let name = settings.name(console).ok().flatten();
                        ui.label(name.unwrap_or_else(|| default_name(console)));
                    }
                    for line in describe_unsaved(texts, one) {
                        ui.colored_label(ui.visuals().error_fg_color, line);
                    }
                    let is_asked = deleting.as_ref() == Some(one);
                    if is_asked {
                        ui.label(texts.get("unsaved_question"));
                    }
                    ui.horizontal(|ui| {
                        if is_asked {
                            // First, so that it is not hit by clicking twice.
                            if ui.button(texts.get("cancel")).clicked() {
                                *deleting = None;
                            }
                            if ui.button(texts.get("delete")).clicked() {
                                deleted = deleting.take();
                            }
                            return;
                        }
                        if let Some(folder) = one.folder()
                            && ui.button(texts.get("open")).clicked()
                        {
                            opened = Some(folder.into());
                        }
                        if one.can_be_deleted() && ui.button(texts.get("delete")).clicked() {
                            if one.has_content {
                                *deleting = Some(one.clone());
                            } else {
                                // There is nothing that could be lost.
                                deleted = Some(one.clone());
                            }
                        }
                    });
                });
            }
        });
        ui.add_space(16.0);
        if let Some(folder) = opened {
            crate::open(folder)?;
        }
        if let Some(one) = deleted {
            UnsavedFiles::open()?.delete(&one)?;
            list.retain(|other| *other != one);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use nxbridge_core::tls::Fingerprint;

    use super::*;

    #[test]
    fn unsaved_changes_are_shown_with_their_reason() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::open_in(dir.path().join("settings")).unwrap();
        settings.set_name(Fingerprint([0xa5; 32]), "Living room").unwrap();
        let console = "a5".repeat(32);
        let notes = dir.path().join(format!("{console}/notes"));
        fs::create_dir_all(&notes).unwrap();
        let note =
            |name: &str, text: &str| fs::write(notes.join(name), format!("{console}\n{text}\n")).unwrap();
        for name in ["5 b.txt", "4 part", "0 mine"] {
            fs::write(notes.join("..").join(name), b"x").unwrap();
        }
        note("5 b.txt", "conflict\n/a/b.txt\nstore whole");
        note("4 part", "disconnected\n/part\nstore part");
        note("3 gone", "open\n/gone\nstore unsure");
        note("2 delete", "no-space\n/c\ndelete");
        note("1 move", "unknown\n/d\nmove /e");
        let (list, result) = UnsavedFiles::open_in(dir.path().into()).list();
        result.unwrap();
        assert_eq!(list.len(), 6);

        let texts = Texts::for_names(["en"]);
        let shown = |list: Vec<One>, problem: Option<&str>, deleting| {
            let state = State { list, problem: problem.map(Into::into), deleting };
            let unsaved = Unsaved { state: Arc::new(Mutex::new(state)) };
            let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
                unsaved.show(ui, &texts, &settings).unwrap();
            });
            output.textures_delta.clear();
            let text = |shape: &egui::Shape| match shape {
                egui::Shape::Text(text) => text.galley.text().to_string() + "\n",
                _ => String::new(),
            };
            output.shapes.iter().map(|s| text(&s.shape)).collect::<String>()
        };
        // One at a time, as the list shows only a part of it.
        let expected = [
            (&["/a/b.txt", "Living room", "changed this file", "Open\n", "Delete\n"][..], &["missing"][..]),
            (&["/part", "was lost", "A part of the content is missing", "Open\n"], &[]),
            (&["/gone", "was ended", "not on this computer any more", "Delete\n"], &["Open"]),
            (&["/c", "to be deleted", "not enough space", "Delete\n"], &["Open"]),
            (&["/d", "moved to /e", "may have been done, or not", "Delete\n"], &["Open"]),
            (&["0 mine", "does not know", "Open\n"], &["Delete"]),
        ];
        for (one, (parts, others)) in list.iter().zip(expected) {
            let all = shown(vec![one.clone()], None, None);
            for part in parts {
                assert!(all.contains(part), "{part}: {all}");
            }
            for other in others.iter().chain(&["Cancel"]) {
                assert!(!all.contains(other), "{other}: {all}");
            }
        }
        assert!(shown(list.clone(), None, Some(list[0].clone())).contains("cannot be undone"));
        assert_eq!(shown(Vec::new(), None, None), "");
        assert!(shown(Vec::new(), Some("access denied"), None).contains("access denied"));
    }
}
