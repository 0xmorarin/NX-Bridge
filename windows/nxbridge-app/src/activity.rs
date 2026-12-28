//! The part of the window with what has happened lately.

use eframe::egui;
use nxbridge::{Activity, Event, Settings, Texts, default_name};
use nxbridge_backup::local_time;
use nxbridge_core::SaveId;

use crate::{backups, saves};

/// Each with the name of its console, the latest first.
pub type Recent = Vec<(String, Activity)>;

pub fn recent(settings: &Settings) -> Recent {
    let name = |c| settings.name(c).ok().flatten().unwrap_or_else(|| default_name(c));
    let all = settings.activity().unwrap_or_default();
    all.into_iter().rev().map(|a| (name(a.console), a)).collect()
}

fn describe(texts: &Texts, event: &Event) -> String {
    let save = |save: &SaveId| {
        let title = texts.with("title_id", &format!("{:016X}", save.title));
        format!("{title} · {}", backups::kind(texts, save.kind, save.user))
    };
    match event {
        Event::Connected => texts.get("activity_connected").into(),
        Event::Disconnected => texts.get("activity_disconnected").into(),
        Event::BackedUp { save: id, is_automatic } => {
            texts.with(if *is_automatic { "activity_automatic" } else { "activity_backed_up" }, &save(id))
        }
        Event::Failed { save: None, why } => texts.with("activity_failed", &saves::problem(texts, why)),
        Event::Failed { save: Some(id), why } => {
            texts.with("activity_failed", &format!("{} · {}", save(id), saves::problem(texts, why)))
        }
    }
}

/// Everything shown that is not from the [`Texts`].
pub fn names(texts: &Texts, recent: &Recent) -> String {
    recent.iter().flat_map(|(name, a)| [name.clone(), describe(texts, &a.event)]).collect()
}

pub fn show(ui: &mut egui::Ui, texts: &Texts, recent: &Recent) {
    if recent.is_empty() {
        return;
    }
    let title = egui::RichText::new(texts.get("activity")).heading();
    egui::CollapsingHeader::new(title).id_salt("activity").show(ui, |ui| {
        for (name, activity) in recent {
            let time = local_time(activity.time).unwrap_or_default().replace('.', ":");
            let text = format!("{time} · {name} · {}", describe(texts, &activity.event));
            let color = match activity.event {
                Event::Failed { .. } => ui.visuals().error_fg_color,
                _ => ui.visuals().text_color(),
            };
            ui.colored_label(color, text);
        }
    });
    ui.add_space(16.0);
}

#[cfg(test)]
mod tests {
    use nxbridge::{LANGUAGES, SaveProblem};
    use nxbridge_backup::Kind;

    use super::*;

    #[test]
    fn events_are_described_in_every_language() {
        let save = SaveId { title: 0xABC, user: 0, kind: Kind::Device, index: 0 };
        let failed = |save| Event::Failed { save, why: SaveProblem::Other("why".into()) };
        for (code, ..) in &LANGUAGES {
            let texts = Texts::for_names([*code]);
            let about_a_save = [
                Event::BackedUp { save, is_automatic: false },
                Event::BackedUp { save, is_automatic: true },
                failed(Some(save)),
            ];
            let mut all: Vec<_> = about_a_save.iter().map(|e| describe(&texts, e)).collect();
            assert!(all.iter().all(|text| text.contains("0000000000000ABC")), "{code}: {all:?}");
            all.extend([Event::Connected, Event::Disconnected, failed(None)].map(|e| describe(&texts, &e)));
            assert!(all.iter().all(|text| !text.is_empty() && !text.contains("{}")), "{code}: {all:?}");
            assert_eq!(all.iter().filter(|text| text.contains("why")).count(), 2, "{code}");
            all.sort();
            all.dedup();
            assert_eq!(all.len(), 6, "{code}: each has its own text");
        }
    }
}
