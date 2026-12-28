//! What has happened lately, for the user to look up. One line of text for each,
//! the oldest first, in the folder with the settings.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{io, path::Path};

use nxbridge_core::SaveId;
use nxbridge_core::tls::Fingerprint;

use crate::backups::{SaveProblem, Words, lock, save_of};
use crate::status_file::fingerprint_of;
use crate::{Overview, Status, files};

/// Older ones are forgotten.
pub const REMEMBERED: usize = 200;

/// Only the program that is connected to the consoles adds something.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Connected,
    Disconnected,
    BackedUp {
        save: SaveId,
        is_automatic: bool,
    },
    /// Without a save, it is about the automatic backups.
    Failed {
        save: Option<SaveId>,
        why: SaveProblem,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    /// In seconds since 1970.
    pub time: u64,
    pub console: Fingerprint,
    pub event: Event,
}

impl Activity {
    pub fn now(console: Fingerprint, event: Event) -> Self {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
        Self { time, console, event }
    }

    fn line(&self) -> String {
        let event = match &self.event {
            Event::Connected => "connected".into(),
            Event::Disconnected => "disconnected".into(),
            Event::BackedUp { save, is_automatic: false } => format!("backed-up {}", Words(save)),
            Event::BackedUp { save, is_automatic: true } => {
                format!("backed-up-automatically {}", Words(save))
            }
            Event::Failed { save: Some(save), why } => format!("failed {} {}", Words(save), why.words()),
            Event::Failed { save: None, why } => format!("automatic-failed {}", why.words()),
        };
        format!("{} {:?} {event}\n", self.time, self.console)
    }

    fn of(line: &str) -> Option<Self> {
        let mut words = line.split(' ');
        let (time, console) = (words.next()?.parse().ok()?, fingerprint_of(words.next()?)?);
        let event = match words.next()? {
            "connected" => Event::Connected,
            "disconnected" => Event::Disconnected,
            "backed-up" => Event::BackedUp { save: save_of(&mut words)?, is_automatic: false },
            "backed-up-automatically" => Event::BackedUp { save: save_of(&mut words)?, is_automatic: true },
            word @ ("failed" | "automatic-failed") => {
                let save = if word == "failed" { Some(save_of(&mut words)?) } else { None };
                Event::Failed { save, why: SaveProblem::of(&words.collect::<Vec<_>>().join(" ")) }
            }
            _ => return None,
        };
        Some(Self { time, console, event })
    }
}

/// Skips lines that make no sense.
pub fn read(path: &Path) -> io::Result<Vec<Activity>> {
    let data = files::read(path)?.unwrap_or_default();
    Ok(String::from_utf8_lossy(&data).lines().filter_map(Activity::of).collect())
}

pub fn add(path: &Path, new: &[Activity]) -> io::Result<()> {
    if new.is_empty() {
        return Ok(());
    }
    let _turn = lock(&ONE_AT_A_TIME);
    let mut all = read(path)?;
    all.extend_from_slice(new);
    let old = all.len().saturating_sub(REMEMBERED);
    files::write(path, all[old..].iter().map(Activity::line).collect::<String>().as_bytes())
}

/// Which consoles came and went.
pub fn changes(before: &Overview, after: &Overview) -> Vec<Activity> {
    let is_connected = |overview: &Overview, console| {
        overview.consoles.iter().any(|(c, s)| *c == console && matches!(s, Status::Connected(_)))
    };
    let mut consoles: Vec<_> = before.consoles.iter().chain(&after.consoles).map(|(c, _)| *c).collect();
    consoles.sort_by_key(|c| c.0);
    consoles.dedup();
    let change = |console| match (is_connected(before, console), is_connected(after, console)) {
        (false, true) => Some(Activity::now(console, Event::Connected)),
        (true, false) => Some(Activity::now(console, Event::Disconnected)),
        _ => None,
    };
    consoles.into_iter().filter_map(change).collect()
}

#[cfg(test)]
mod tests {
    use nxbridge_backup::Kind;

    use super::*;
    use crate::Problem;

    const CONSOLE: Fingerprint = Fingerprint([0xa5; 32]);

    #[test]
    fn everything_is_read_as_it_was_written() {
        let save = SaveId { title: 0x0100, user: 7, kind: Kind::Account, index: 2 };
        let why = SaveProblem::Other("two words".into());
        let events = [
            Event::Connected,
            Event::Disconnected,
            Event::BackedUp { save, is_automatic: false },
            Event::BackedUp { save, is_automatic: true },
            Event::Failed { save: Some(save), why: SaveProblem::NoSpace },
            Event::Failed { save: Some(save), why: why.clone() },
            Event::Failed { save: None, why },
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity");
        assert_eq!(read(&path).unwrap(), []);
        let all = events.map(|event| Activity::now(CONSOLE, event));
        add(&path, &all[..2]).unwrap();
        add(&path, &all[2..]).unwrap();
        assert_eq!(read(&path).unwrap(), all);
    }

    #[test]
    fn only_the_latest_are_kept_and_damaged_ones_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity");
        std::fs::write(&path, format!("\nx\n1 {CONSOLE:?}\n1 {CONSOLE:?} failed 1\n\u{e9}")).unwrap();
        for time in 0..REMEMBERED as u64 + 3 {
            add(&path, &[Activity { time, console: CONSOLE, event: Event::Connected }]).unwrap();
        }
        let times: Vec<_> = read(&path).unwrap().iter().map(|a| a.time).collect();
        assert_eq!(times, (3..REMEMBERED as u64 + 3).collect::<Vec<_>>());
    }

    #[test]
    fn only_coming_and_going_is_a_change() {
        let with = |status: &[Status]| Overview {
            problem: None,
            consoles: status.iter().map(|s| (CONSOLE, s.clone())).collect(),
        };
        let (on, off) = (Status::Connected("N:".into()), Status::Waiting(Problem::NotFound));
        let events = |before: &[Status], after: &[Status]| -> Vec<_> {
            changes(&with(before), &with(after)).into_iter().map(|a| a.event).collect()
        };
        let [on, off] = [[on], [off]];
        assert_eq!(events(&[], &on), [Event::Connected]);
        assert_eq!(events(&off, &on), [Event::Connected]);
        assert_eq!(events(&on, &off), [Event::Disconnected]);
        assert_eq!(events(&on, &[]), [Event::Disconnected]);
        assert_eq!(events(&on, &on), []);
        assert_eq!(events(&off, &[Status::Waiting(Problem::Refused)]), []);
    }
}
