//! The part of a console with its saves.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use eframe::egui;
use nxbridge::{BackupClient, KEPT, SaveProblem, Settings, Texts};
use nxbridge_backup::Environment;
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{SaveId, SaveInfo};

use crate::backups::{environment, kind, size};

/// What happens to a save.
#[derive(Clone, Debug, PartialEq)]
enum Job {
    Waiting,
    /// Bytes read, and their total.
    Running(u64, u64),
    Done,
    Failed(SaveProblem),
}

/// `None` until the console has answered.
type List = Option<Result<(Environment, Vec<SaveInfo>), SaveProblem>>;

/// The saves of one console, as long as they are shown or used.
#[derive(Default)]
struct Console {
    is_shown: bool,
    list: List,
    is_automatic: bool,
    /// What went wrong with the latest automatic backups.
    failure: Option<SaveProblem>,
    jobs: HashMap<SaveId, Job>,
    waiting: VecDeque<SaveId>,
    /// Whether a thread takes care of those that wait.
    is_working: bool,
    is_cancelled: bool,
}

impl Console {
    fn add(&mut self, save: SaveId) {
        if !matches!(self.jobs.get(&save), Some(Job::Waiting | Job::Running(..))) {
            self.jobs.insert(save, Job::Waiting);
            self.waiting.push_back(save);
        }
    }

    /// The next save to back up. Without one, the thread has to end.
    fn next(&mut self) -> Option<SaveId> {
        if self.is_cancelled {
            for save in self.waiting.drain(..) {
                self.jobs.insert(save, Job::Failed(SaveProblem::Cancelled));
            }
        }
        let next = self.waiting.pop_front();
        self.is_working = next.is_some();
        next
    }
}

#[derive(Default)]
pub struct AllSaves {
    consoles: Arc<Mutex<HashMap<Fingerprint, Console>>>,
}

type Consoles = Mutex<HashMap<Fingerprint, Console>>;

fn lock(consoles: &Consoles) -> MutexGuard<'_, HashMap<Fingerprint, Console>> {
    consoles.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn problem(texts: &Texts, problem: &SaveProblem) -> String {
    let key = match problem {
        SaveProblem::NotRunning => "not_running",
        SaveProblem::NotConnected => "not_connected",
        SaveProblem::Disconnected => "disconnected",
        SaveProblem::NoSaves => "no_saves",
        SaveProblem::Running => "title_running",
        SaveProblem::NotFound => "save_gone",
        SaveProblem::KeepsChanging => "keeps_changing",
        SaveProblem::NoSpace => "no_space",
        SaveProblem::Corrupt => "stored_wrong",
        SaveProblem::Unsupported => "unsupported_save",
        SaveProblem::Cancelled => "cancelled",
        SaveProblem::Exists => "exists",
        SaveProblem::Unknown => "why_unknown",
        SaveProblem::Partial => "trash_partial",
        SaveProblem::Other(why) => return texts.with("problem", why),
    };
    texts.get(key).into()
}

/// A backup is made one after the other, as the console has one save open at a
/// time.
fn work(consoles: &Consoles, console: Fingerprint, context: &egui::Context) {
    let client = BackupClient::default();
    let set = |save, job| {
        lock(consoles).entry(console).or_default().jobs.insert(save, job);
        context.request_repaint();
    };
    loop {
        let Some(save) = lock(consoles).entry(console).or_default().next() else { break };
        set(save, Job::Running(0, 0));
        let result = client.back_up(console, &save, |done, total| {
            set(save, Job::Running(done, total));
            !lock(consoles).entry(console).or_default().is_cancelled
        });
        set(save, result.map_or_else(Job::Failed, |_| Job::Done));
    }
    context.request_repaint();
}

impl AllSaves {
    /// Whether a console has answered with its saves.
    pub fn are_offered(&self) -> bool {
        lock(&self.consoles).values().any(|console| matches!(console.list, Some(Ok(_))))
    }

    fn load(&self, settings: &Arc<Settings>, console: Fingerprint, context: &egui::Context) {
        let (consoles, context, settings) = (self.consoles.clone(), context.clone(), settings.clone());
        thread::spawn(move || {
            let client = BackupClient::default();
            let (failure, is_automatic) = (client.automatic(console).err(), settings.is_automatic(console));
            let list = client.saves(console);
            {
                let mut consoles = lock(&consoles);
                let console = consoles.entry(console).or_default();
                (console.list, console.failure, console.is_automatic) = (Some(list), failure, is_automatic);
            }
            context.request_repaint();
        });
    }

    /// Shows the saves of a console that is connected. Fails if a setting cannot be
    /// stored.
    pub fn show(
        &self,
        ui: &mut egui::Ui,
        texts: &Texts,
        settings: &Arc<Settings>,
        id: Fingerprint,
    ) -> io::Result<()> {
        let mut consoles = lock(&self.consoles);
        let console = consoles.entry(id).or_default();
        if ui.selectable_label(console.is_shown, texts.get("saves")).clicked() {
            console.is_shown = !console.is_shown;
            if console.is_shown && !console.is_working {
                console.list = None;
                console.jobs.clear();
                self.load(settings, id, ui.ctx());
            }
        }
        if !console.is_shown {
            return Ok(());
        }
        let (system, saves) = match &console.list {
            None => {
                ui.spinner();
                return Ok(());
            }
            Some(Err(why)) => {
                ui.label(problem(texts, why));
                return Ok(());
            }
            Some(Ok((system, saves))) => (*system, saves.clone()),
        };
        ui.label(texts.get("saves_hint"));
        let mut result = Ok(());
        if ui.checkbox(&mut console.is_automatic, texts.get("automatic")).changed() {
            result = settings.set_automatic(id, console.is_automatic);
            console.is_automatic = settings.is_automatic(id);
        }
        ui.label(egui::RichText::new(texts.with("automatic_hint", &KEPT.to_string())).small());
        if let Some(why) = console.failure.as_ref().filter(|_| console.is_automatic) {
            let text = texts.with("automatic_failed", &problem(texts, why));
            ui.colored_label(ui.visuals().error_fg_color, text);
        }
        if saves.is_empty() {
            ui.label(texts.get("no_save_data"));
            return result;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(environment(system));
            if ui.button(texts.get("back_up_all")).clicked() {
                saves.iter().for_each(|s| console.add(s.id));
            }
            let button = egui::Button::new(texts.get("cancel"));
            if ui.add_enabled(console.is_working && !console.is_cancelled, button).clicked() {
                console.is_cancelled = true;
            }
        });
        egui::ScrollArea::vertical().id_salt(id.0).max_height(260.0).auto_shrink([false, true]).show(
            ui,
            |ui| {
                for save in &saves {
                    ui.push_id(save.id, |ui| show_save(ui, texts, console, save));
                }
            },
        );
        if !console.waiting.is_empty() && !console.is_working {
            (console.is_working, console.is_cancelled) = (true, false);
            let (consoles, context) = (self.consoles.clone(), ui.ctx().clone());
            thread::spawn(move || work(&consoles, id, &context));
        }
        result
    }
}

fn show_save(ui: &mut egui::Ui, texts: &Texts, console: &mut Console, save: &SaveInfo) {
    let job = console.jobs.get(&save.id).cloned();
    ui.horizontal_wrapped(|ui| {
        let is_busy = matches!(job, Some(Job::Waiting | Job::Running(..)));
        if ui.add_enabled(!is_busy, egui::Button::new(texts.get("back_up"))).clicked() {
            console.add(save.id);
        }
        let title = texts.with("title_id", &format!("{:016X}", save.id.title));
        ui.label(format!("{title} · {} · {}", kind(texts, save.id.kind, save.id.user), size(save.size)));
    });
    match job {
        None => return,
        Some(Job::Waiting) => ui.label(texts.get("waiting")),
        Some(Job::Running(done, total)) => {
            let part = if total == 0 { 0.0 } else { done as f32 / total as f32 };
            ui.add(egui::ProgressBar::new(part).text(format!("{} / {}", size(done), size(total))))
        }
        Some(Job::Done) => ui.label(texts.get("backed_up")),
        Some(Job::Failed(why)) => ui.colored_label(ui.visuals().error_fg_color, problem(texts, &why)),
    };
}

#[cfg(test)]
mod tests {
    use nxbridge_backup::Kind;

    use super::*;

    const A: SaveId = SaveId { title: 1, user: 2, kind: Kind::Account, index: 0 };
    const B: SaveId = SaveId { title: 2, ..A };

    #[test]
    fn saves_wait_for_their_turn_once() {
        let mut console = Console::default();
        for save in [A, B, A] {
            console.add(save);
        }
        assert_eq!((console.next(), console.is_working), (Some(A), true));
        console.jobs.insert(A, Job::Running(1, 2));
        console.add(A);
        assert_eq!(console.next(), Some(B));
        assert_eq!((console.next(), console.is_working), (None, false));
        console.jobs.insert(A, Job::Done);
        console.add(A);
        assert_eq!(console.next(), Some(A));
    }

    #[test]
    fn cancelling_ends_those_that_wait() {
        let mut console = Console::default();
        console.add(A);
        console.add(B);
        console.next();
        console.is_cancelled = true;
        assert_eq!(console.next(), None);
        assert_eq!(console.jobs[&B], Job::Failed(SaveProblem::Cancelled));
        console.is_cancelled = false;
        console.add(B);
        assert_eq!(console.next(), Some(B));
    }

    #[test]
    fn only_an_answer_offers_saves() {
        let saves = AllSaves::default();
        let set = |list| lock(&saves.consoles).entry(Fingerprint([1; 32])).or_default().list = list;
        assert!(!saves.are_offered());
        set(None);
        assert!(!saves.are_offered());
        set(Some(Err(SaveProblem::NoSaves)));
        assert!(!saves.are_offered());
        set(Some(Ok((Environment::SysMmc, Vec::new()))));
        assert!(saves.are_offered());
    }

    #[test]
    fn problems_are_described_in_every_language() {
        use SaveProblem::*;
        let all = [
            NotRunning,
            NotConnected,
            Disconnected,
            NoSaves,
            Running,
            NotFound,
            KeepsChanging,
            NoSpace,
            Corrupt,
            Unsupported,
            Cancelled,
            Exists,
            Unknown,
            Partial,
        ];
        for (code, ..) in &nxbridge::LANGUAGES {
            let texts = Texts::for_names([*code]);
            for why in &all {
                let text = problem(&texts, why);
                assert!(!text.is_empty() && !text.contains("{}"), "{code} {why:?}");
            }
            assert!(problem(&texts, &Other("why".into())).contains("why"), "{code}");
        }
    }
}
