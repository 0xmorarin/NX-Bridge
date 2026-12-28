//! What programs changed through the drive, but the console did not store.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use eframe::egui;
use nxbridge::{Reason, Settings, Texts, Unsaved as One, UnsavedFiles, Why, default_name};

use crate::REFRESH;

#[derive(Default)]
struct State {
    list: Vec<One>,
    /// The one that the user is asked about.
    deleting: Option<One>,
}

pub struct Unsaved {
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn why(texts: &Texts, reason: &Reason) -> String {
    let key = match reason {
        Reason::Interrupted => "why_interrupted",
        Reason::Failed(Why::Conflict) => "why_conflict",
        Reason::Failed(Why::NoSpace) => "why_space",
        Reason::Failed(Why::Disconnected) => "why_disconnected",
        Reason::Failed(Why::Other(why)) => return texts.with("problem", why),
    };
    texts.get(key).into()
}

impl Unsaved {
    pub fn new(context: &egui::Context) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let (to, context) = (state.clone(), context.clone());
        thread::spawn(move || {
            loop {
                let list = UnsavedFiles::open().and_then(|all| all.list()).unwrap_or_default();
                if lock(&to).list != list {
                    lock(&to).list = list;
                    context.request_repaint();
                }
                thread::sleep(REFRESH);
            }
        });
        Self { state }
    }

    /// Everything shown that is not from the [`Texts`].
    pub fn names(&self) -> String {
        lock(&self.state).list.iter().map(|one| one.path.as_str()).collect()
    }

    /// Shows nothing if everything was stored. Fails if something the user asked
    /// for cannot be done.
    pub fn show(&self, ui: &mut egui::Ui, texts: &Texts, settings: &Settings) -> io::Result<()> {
        let mut state = lock(&self.state);
        let State { list, deleting } = &mut *state;
        if list.is_empty() {
            return Ok(());
        }
        let (mut opened, mut deleted): (Option<PathBuf>, Option<One>) = (None, None);
        ui.heading(texts.get("unsaved"));
        ui.label(texts.get("unsaved_hint"));
        egui::ScrollArea::vertical().id_salt("unsaved").max_height(260.0).show(ui, |ui| {
            for (i, one) in list.iter().enumerate() {
                ui.push_id(i, |ui| {
                    ui.strong(&one.path);
                    let console = settings.name(one.console).ok().flatten();
                    ui.label(console.unwrap_or_else(|| default_name(one.console)));
                    if one.file.is_none() {
                        ui.label(texts.get("unsaved_delete"));
                    }
                    ui.colored_label(ui.visuals().error_fg_color, why(texts, &one.reason));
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
                        } else if one.file.is_none() {
                            // There is no content that could be lost.
                            if ui.button(texts.get("delete")).clicked() {
                                deleted = Some(one.clone());
                            }
                        } else {
                            if ui.button(texts.get("open")).clicked() {
                                opened = one.file.as_ref().and_then(|f| Some(f.parent()?.into()));
                            }
                            if ui.button(texts.get("delete")).clicked() {
                                *deleting = Some(one.clone());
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
        let notes = dir.path().join("a5/notes");
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("../2 b.txt"), b"x").unwrap();
        let console = "a5".repeat(32);
        fs::write(notes.join("2 b.txt"), format!("{console}\nconflict\n/a/b.txt\n")).unwrap();
        fs::write(notes.join("1 not deleted"), format!("{console}\nno-space\n/c\n")).unwrap();
        let list = UnsavedFiles::open_in(dir.path().into()).list().unwrap();
        assert_eq!(list.len(), 2);

        let texts = Texts::for_names(["en"]);
        let shown = |list: Vec<One>, deleting| {
            let unsaved = Unsaved { state: Arc::new(Mutex::new(State { list, deleting })) };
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
        let all = shown(list.clone(), None);
        for part in ["/a/b.txt", "Living room", "changed this file", "/c", "could not be deleted", "Open\n"] {
            assert!(all.contains(part), "{part}: {all}");
        }
        assert!(!all.contains("Cancel"));
        assert!(shown(list.clone(), Some(list[0].clone())).contains("cannot be undone"));
        assert_eq!(shown(Vec::new(), None), "");
    }
}
