//! The window for pairing consoles, naming them and seeing their state.
#![windows_subsystem = "windows"]

mod activity;
mod backups;
mod folder_dialog;
mod fonts;
mod saves;
#[cfg(feature = "writing")]
mod trash;
#[cfg(feature = "writing")]
mod unsaved;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use backups::Backups;
use eframe::egui::{self, Color32};
use nxbridge::{
    Autostart, BackupClient, Instance, LANGUAGES, Overview, Problem, Settings, Status, Texts, Traffic, cards,
    default_name, is_running, pair,
};
use nxbridge_core::tls::Fingerprint;
use saves::AllSaves;

const TRAY: &str = "nxbridge-tray.exe";
const WINFSP: &str = "https://winfsp.dev/rel/";
/// Its licence asks for this notice and the link.
const WINFSP_NOTICE: &str = "WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos";
const WINFSP_SOURCE: &str = "https://github.com/winfsp/winfsp";
const REFRESH: Duration = Duration::from_secs(1);

/// What is going on outside of this window.
#[derive(Clone, Default, PartialEq)]
struct Outside {
    is_running: bool,
    overview: Overview,
    cards: Vec<String>,
    is_autostart: bool,
    /// Only of consoles with which something is transferred.
    speeds: Vec<(Fingerprint, Traffic)>,
    recent: activity::Recent,
}

#[derive(Default)]
struct Shared {
    outside: Outside,
    /// The card that is being paired.
    pairing: Option<String>,
    /// What came of the last attempt.
    paired: Option<Result<(), String>>,
}

struct App {
    settings: Arc<Settings>,
    texts: Texts,
    shared: Arc<Mutex<Shared>>,
    /// Names as they are being edited.
    names: HashMap<Fingerprint, String>,
    /// The console that the user is asked about.
    removing: Option<Fingerprint>,
    backups: Backups,
    #[cfg(feature = "writing")]
    trash: trash::Trash,
    #[cfg(feature = "writing")]
    unsaved: unsaved::Unsaved,
    saves: AllSaves,
    fonts: Vec<&'static str>,
    is_language_open: bool,
    problem: Option<String>,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tray() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(TRAY))
}

fn autostart() -> io::Result<Autostart> {
    Autostart::new("NX Bridge", &tray()?)
}

/// Opens a drive or an address the way the user is used to.
fn open(what: impl AsRef<OsStr>) -> io::Result<()> {
    Command::new("explorer").arg(what).spawn().map(drop)
}

fn look_outside(settings: &Settings) -> Outside {
    let is_running = is_running();
    let mut overview = if is_running { settings.overview().unwrap_or_default() } else { Overview::default() };
    // The overview may not know yet what was paired or removed a moment ago.
    if let Ok(consoles) = settings.consoles() {
        overview.consoles.retain(|(c, _)| consoles.contains(c));
        for console in consoles {
            if overview.consoles.iter().all(|(c, _)| *c != console) {
                overview.consoles.push((console, Status::Waiting(Problem::Starting)));
            }
        }
    }
    overview.consoles.sort_by_key(|(c, _)| c.0);
    let is_autostart = autostart().and_then(|a| a.is_enabled()).unwrap_or(false);
    Outside {
        is_running,
        overview,
        cards: cards(),
        is_autostart,
        speeds: Vec::new(),
        recent: activity::recent(settings),
    }
}

/// What was last known of each console, to find out how fast it transfers.
#[derive(Default)]
struct Meter(HashMap<Fingerprint, (Instant, Traffic)>);

impl Meter {
    /// Bytes per second since the last time, or `None` if there were none.
    fn speed(&mut self, console: Fingerprint, now: Instant, traffic: Traffic) -> Option<Traffic> {
        let (then, before) = self.0.insert(console, (now, traffic))?;
        let seconds = now.duration_since(then).as_secs_f64();
        // It starts at 0 again with each connection.
        let speed = |now: u64, before: u64| match now.checked_sub(before) {
            Some(n) if seconds > 0.0 => (n as f64 / seconds) as u64,
            _ => 0,
        };
        let received = speed(traffic.received, before.received);
        let speed = Traffic { received, sent: speed(traffic.sent, before.sent) };
        (speed != Traffic::default()).then_some(speed)
    }

    fn look(&mut self, overview: &Overview) -> Vec<(Fingerprint, Traffic)> {
        let is_connected = |status: &Status| matches!(status, Status::Connected(_));
        let connected: Vec<_> =
            overview.consoles.iter().filter(|(_, status)| is_connected(status)).map(|(c, _)| *c).collect();
        self.0.retain(|console, _| connected.contains(console));
        let client = BackupClient::default();
        let speed = |c| Some((c, self.speed(c, Instant::now(), client.traffic(c).ok()?)?));
        connected.into_iter().filter_map(speed).collect()
    }
}

fn describe_speed(texts: &Texts, speed: Traffic) -> Vec<String> {
    let all = [("receiving", speed.received), ("sending", speed.sent)];
    let is_shown = all.into_iter().filter(|(_, n)| *n > 0);
    is_shown.map(|(key, n)| texts.with(key, &format!("{}/s", backups::size(n)))).collect()
}

impl App {
    fn new(settings: Settings, context: &egui::Context) -> Self {
        let settings = Arc::new(settings);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (s, to, ctx) = (settings.clone(), shared.clone(), context.clone());
        // Drives can take long to answer, which must not stop the window.
        thread::spawn(move || {
            let mut meter = Meter::default();
            loop {
                let mut outside = look_outside(&s);
                outside.speeds = meter.look(&outside.overview);
                let is_new = lock(&to).outside != outside;
                if is_new {
                    lock(&to).outside = outside;
                    ctx.request_repaint();
                }
                thread::sleep(REFRESH);
            }
        });
        let texts = Texts::new(&settings);
        Self {
            backups: Backups::new(settings.clone(), context),
            saves: AllSaves::default(),
            #[cfg(feature = "writing")]
            trash: trash::Trash::default(),
            #[cfg(feature = "writing")]
            unsaved: unsaved::Unsaved::new(context),
            settings,
            texts,
            shared,
            names: HashMap::new(),
            removing: None,
            fonts: Vec::new(),
            is_language_open: false,
            problem: None,
        }
    }

    /// Loads the fonts that the texts need. They are used from the next frame on.
    fn update_fonts(&mut self, context: &egui::Context) {
        let mut text: String = self.names.values().map(String::as_str).collect();
        text += &self.backups.names();
        text += &activity::names(&self.texts, &lock(&self.shared).outside.recent);
        #[cfg(feature = "writing")]
        {
            text += &self.trash.names();
            text += &self.unsaved.names();
        }
        if self.is_language_open {
            text.extend(LANGUAGES.iter().map(|(_, name, _)| *name));
        }
        let files = fonts::files_for(self.texts.code(), &text);
        if files != self.fonts {
            context.set_fonts(fonts::load(&files));
            self.fonts = files;
            context.request_repaint();
        }
    }

    fn check(&mut self, result: io::Result<()>) {
        self.problem = result.err().map(|e| self.texts.with("problem", &e.to_string()));
    }

    fn show_consoles(&mut self, ui: &mut egui::Ui, outside: &Outside) {
        ui.heading(self.texts.get("consoles"));
        if !outside.is_running {
            ui.horizontal_wrapped(|ui| {
                ui.label(self.texts.get("not_running"));
                if ui.button(self.texts.get("start")).clicked() {
                    let result = tray().and_then(|tray| Command::new(tray).spawn().map(drop));
                    self.check(result);
                }
            });
        }
        if outside.overview.consoles.is_empty() {
            let problem = outside.overview.problem.as_ref().unwrap_or(&Problem::NothingPaired);
            ui.label(self.texts.problem(problem));
        }
        for (console, status) in &outside.overview.consoles {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                self.show_console(ui, *console, status, outside.is_running);
                let speed = outside.speeds.iter().find(|(c, _)| c == console);
                for text in speed.iter().flat_map(|(_, speed)| describe_speed(&self.texts, *speed)) {
                    ui.label(text);
                }
            });
        }
        if !outside.overview.consoles.is_empty() {
            ui.label(self.texts.get("rename_hint"));
        }
    }

    fn show_console(&mut self, ui: &mut egui::Ui, console: Fingerprint, status: &Status, is_running: bool) {
        let settings = self.settings.clone();
        let name = self
            .names
            .entry(console)
            .or_insert_with(|| settings.name(console).ok().flatten().unwrap_or_default());
        let mut result = None;
        ui.horizontal_wrapped(|ui| {
            let label = ui.label(self.texts.get("name"));
            let edit = egui::TextEdit::singleline(name).hint_text(default_name(console)).desired_width(240.0);
            if ui.add(edit).labelled_by(label.id).lost_focus() {
                result = Some(settings.set_name(console, name));
                // Shows what was kept of it.
                *name = settings.name(console).ok().flatten().unwrap_or_default();
            }
            if let Status::Connected(place) = status
                && ui.button(format!("{} {place}", self.texts.get("open"))).clicked()
            {
                result = Some(open(format!("{place}\\")));
            }
            if self.removing != Some(console) && ui.button(self.texts.get("remove")).clicked() {
                self.removing = Some(console);
            }
        });
        if self.removing == Some(console) {
            ui.label(self.texts.get("remove_question"));
            ui.horizontal(|ui| {
                // First, so that it is not hit by clicking twice.
                if ui.button(self.texts.get("cancel")).clicked() {
                    self.removing = None;
                }
                if ui.button(self.texts.get("remove")).clicked() {
                    result = Some(settings.remove_console(console));
                    self.removing = None;
                    self.names.remove(&console);
                    lock(&self.shared).outside.overview.consoles.retain(|(c, _)| *c != console);
                }
            });
        }
        if is_running {
            let color = match status {
                Status::Connected(_) => Color32::from_rgb(0x2e, 0x8b, 0x57),
                Status::Waiting(_) => ui.visuals().text_color(),
            };
            ui.colored_label(color, self.texts.status(status));
            if *status == Status::Waiting(Problem::NoWinFsp)
                && ui.button(self.texts.get("get_winfsp")).clicked()
            {
                result = Some(open(WINFSP));
            }
        }
        if is_running && matches!(status, Status::Connected(_)) {
            let shown = self.saves.show(ui, &self.texts, &self.settings, console);
            result = result.or(shown.err().map(Err));
            #[cfg(feature = "writing")]
            self.trash.show(ui, &self.texts, console);
        }
        if let Some(result) = result {
            self.check(result);
        }
    }

    fn show_pairing(&self, ui: &mut egui::Ui, outside: &Outside) {
        ui.heading(self.texts.get("add_console"));
        ui.label(self.texts.get("add_help"));
        let (pairing, paired) = {
            let shared = lock(&self.shared);
            (shared.pairing.clone(), shared.paired.clone())
        };
        if outside.cards.is_empty() {
            ui.label(self.texts.get("no_card"));
        }
        for card in &outside.cards {
            ui.horizontal(|ui| {
                ui.label(self.texts.with("card", card));
                ui.add_enabled_ui(pairing.is_none(), |ui| {
                    if ui.button(self.texts.get("pair")).clicked() {
                        self.pair(card.clone(), ui.ctx().clone());
                    }
                });
                if pairing.as_ref() == Some(card) {
                    ui.spinner();
                }
            });
        }
        match paired {
            Some(Ok(())) => ui.label(self.texts.get("paired")),
            Some(Err(why)) => ui.colored_label(ui.visuals().error_fg_color, why),
            None => return,
        };
    }

    fn pair(&self, card: String, context: egui::Context) {
        let (settings, shared, texts) = (self.settings.clone(), self.shared.clone(), self.texts);
        {
            let mut shared = lock(&shared);
            shared.pairing = Some(card.clone());
            shared.paired = None;
        }
        // Cards can be slow.
        thread::spawn(move || {
            let result = pair(&settings, card.as_ref()).map(drop).map_err(|e| texts.pair_error(&e));
            let mut shared = lock(&shared);
            shared.pairing = None;
            shared.paired = Some(result);
            context.request_repaint();
        });
    }

    fn show_settings(&mut self, ui: &mut egui::Ui, outside: &Outside) {
        let mut is_autostart = outside.is_autostart;
        if ui.checkbox(&mut is_autostart, self.texts.get("autostart")).changed() {
            let result = autostart().and_then(|a| if is_autostart { a.enable() } else { a.disable() });
            if result.is_ok() {
                lock(&self.shared).outside.is_autostart = is_autostart;
            }
            self.check(result);
        }
        let old = self.settings.language().ok().flatten();
        let mut chosen = old.clone();
        ui.horizontal(|ui| {
            let label = ui.label(self.texts.get("language"));
            let same = self.texts.get("language_of_windows");
            let name =
                LANGUAGES.iter().find(|(code, ..)| Some(*code) == old.as_deref()).map_or(same, |l| l.1);
            let list = egui::ComboBox::from_id_salt("language").selected_text(name).show_ui(ui, |ui| {
                ui.selectable_value(&mut chosen, None, same);
                for (code, name, _) in &LANGUAGES {
                    ui.selectable_value(&mut chosen, Some((*code).into()), *name);
                }
            });
            self.is_language_open = list.inner.is_some();
            list.response.labelled_by(label.id);
        });
        if chosen != old {
            let result = self.settings.set_language(chosen.as_deref());
            self.check(result);
            self.texts = Texts::new(&self.settings);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let outside = lock(&self.shared).outside.clone();
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                if let Some(problem) = self.backups.take_problem() {
                    self.check(Err(problem));
                }
                if let Some(problem) = &self.problem {
                    ui.colored_label(ui.visuals().error_fg_color, problem);
                }
                self.show_consoles(ui, &outside);
                ui.add_space(16.0);
                #[cfg(feature = "writing")]
                {
                    let shown = self.unsaved.show(ui, &self.texts, &self.settings);
                    if shown.is_err() {
                        self.check(shown);
                    }
                }
                self.show_pairing(ui, &outside);
                ui.add_space(16.0);
                if self.backups.show(ui, &self.texts, self.saves.are_offered()) {
                    ui.add_space(16.0);
                }
                activity::show(ui, &self.texts, &outside.recent);
                ui.separator();
                self.show_settings(ui, &outside);
                ui.add_space(16.0);
                if ui.link(egui::RichText::new(WINFSP_NOTICE).small()).clicked() {
                    self.check(open(WINFSP_SOURCE));
                }
            });
        });
        self.update_fonts(ui.ctx());
    }
}

fn main() -> eframe::Result {
    // Without it, only the installer does not know about the window.
    let _window = Instance::of_window();
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../icon/nx-bridge.png"));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon.expect("it is a proper image"))
            .with_inner_size([620.0, 520.0])
            .with_min_inner_size([420.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        "NX Bridge",
        options,
        Box::new(|creation| {
            let mut app = App::new(Settings::open()?, &creation.egui_ctx);
            app.update_fonts(&creation.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_being_transferred_has_a_speed() {
        let (mut meter, start) = (Meter::default(), Instant::now());
        let console = Fingerprint([1; 32]);
        let mut speed = |seconds, received, sent| {
            meter.speed(console, start + Duration::from_secs(seconds), Traffic { received, sent })
        };
        // What was transferred before is no speed.
        assert_eq!(speed(0, 5_000_000, 0), None);
        assert_eq!(speed(2, 9_000_000, 0), Some(Traffic { received: 2_000_000, sent: 0 }));
        assert_eq!(speed(3, 9_000_000, 500), Some(Traffic { received: 0, sent: 500 }));
        assert_eq!(speed(4, 9_000_000, 500), None);
        // A new connection.
        assert_eq!(speed(5, 1000, 0), None);
        assert_eq!(speed(6, 3000, 0), Some(Traffic { received: 2000, sent: 0 }));
        assert_eq!(speed(6, 4000, 0), None);
    }

    #[test]
    fn speeds_are_described_in_every_language() {
        for (code, ..) in &LANGUAGES {
            let texts = Texts::for_names([*code]);
            let all = describe_speed(&texts, Traffic { received: 2_000_000, sent: 3_000_000 });
            assert!(matches!(&all[..], [a, b] if a.contains("2.0 MB/s") && b.contains("3.0 MB/s")), "{code}");
            assert_eq!(describe_speed(&texts, Traffic { received: 0, sent: 1 }).len(), 1);
        }
    }
}
