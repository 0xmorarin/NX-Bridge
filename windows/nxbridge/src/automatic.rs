//! Backs up saves that have changed, without being asked for.
//!
//! The number of its last change tells whether there is a backup of a save as it
//! is now, and that backup must be undamaged. For a system on the SD card, which
//! can be another one than last time, the number only counts after the save was
//! compared with the backup once since the console was started. A save whose title
//! is running cannot be read. It is looked at more often from then on, so that it
//! is backed up soon after the title has ended.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use nxbridge_backup::{Environment, Folders, Kind, Manifest, Options, Save, check};
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{RemoteError, SaveId, Saves, System};

use crate::backups::{Connected, ask, lock};
use crate::{BackupService, Event, SaveProblem, Shared};

/// Automatic backups that are kept of each save.
pub const KEPT: usize = 20;

/// How often the saves are looked at.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// Those that could not be read, and for changed settings and connections.
    pub waiting: Duration,
    pub all: Duration,
    /// Time between two saves, for the sake of the game that may be running.
    pub gap: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            waiting: Duration::from_secs(60),
            all: Duration::from_secs(15 * 60),
            gap: Duration::from_millis(250),
        }
    }
}

struct Watch {
    /// The connection that this is about.
    id: u64,
    next: Instant,
    /// Saves whose title was running, or that kept changing.
    waiting: HashSet<SaveId>,
    /// Which run of the console had which change of a save in its backup.
    compared: HashMap<SaveId, (u64, u64)>,
}

impl BackupService {
    /// Makes automatic backups from now on, as long as this program runs, of the
    /// consoles for which the user wants them.
    pub fn start_automatic(&self, pace: Pace) {
        let service = self.clone();
        thread::spawn(move || {
            let mut watches = HashMap::new();
            loop {
                service.look_at_all(pace, &mut watches);
                thread::sleep(pace.waiting);
            }
        });
    }

    fn look_at_all(&self, pace: Pace, watches: &mut HashMap<Fingerprint, Watch>) {
        let connected = self.connected();
        let is_wanted = |console| self.settings.is_automatic(console);
        watches.retain(|console, watch| {
            is_wanted(*console) && connected.iter().any(|(c, now)| c == console && now.id == watch.id)
        });
        for (console, mut connection) in connected {
            if !is_wanted(console) {
                lock(&self.failures).remove(&console);
                continue;
            }
            let start = Instant::now();
            let new = || Watch {
                id: connection.id,
                next: start,
                waiting: HashSet::new(),
                compared: HashMap::new(),
            };
            let watch = watches.entry(console).or_insert_with(new);
            let is_full = watch.next <= start;
            if !is_full && watch.waiting.is_empty() {
                continue;
            }
            match self.look_at(console, &mut connection, watch, is_full, pace.gap) {
                // Tried again as soon as there is a connection.
                Err(SaveProblem::Disconnected | SaveProblem::Cancelled) => continue,
                Err(problem) => {
                    let before = lock(&self.failures).insert(console, problem.clone());
                    // Not each time it is tried again.
                    if before.as_ref() != Some(&problem) {
                        self.remember(console, Event::Failed { save: None, why: problem });
                    }
                }
                // The others may still have a problem.
                Ok(()) if is_full => drop(lock(&self.failures).remove(&console)),
                Ok(()) => {}
            }
            if is_full {
                watch.next = Instant::now() + pace.all;
            }
        }
    }

    /// Looks at the saves of a console, and returns the first problem after trying
    /// all of them, unless there is no use in going on.
    fn look_at(
        &self,
        console: Fingerprint,
        connection: &mut Connected,
        watch: &mut Watch,
        is_full: bool,
        gap: Duration,
    ) -> Result<(), SaveProblem> {
        let saves: Vec<_> = if is_full {
            watch.waiting.clear();
            let _turn = lock(&connection.turn);
            let all = ask(&mut connection.client, Shared::saves)?;
            // The rest is not made by playing, and the console can get it again.
            let is_played = |id: &SaveId| matches!(id.kind, Kind::Account | Kind::Device);
            all.into_iter().map(|s| s.id).filter(is_played).collect()
        } else {
            watch.waiting.iter().copied().collect()
        };
        let mut result = Ok(());
        for (i, id) in saves.into_iter().enumerate() {
            if i > 0 {
                thread::sleep(gap);
            }
            match self.look_at_save(console, connection, &mut watch.compared, id) {
                Ok(()) | Err(SaveProblem::NotFound) => {
                    watch.waiting.remove(&id);
                }
                Err(SaveProblem::Running | SaveProblem::KeepsChanging) => {
                    watch.waiting.insert(id);
                }
                Err(
                    why @ (SaveProblem::Disconnected
                    | SaveProblem::Cancelled
                    | SaveProblem::NoSaves
                    | SaveProblem::NoSpace),
                ) => return Err(why),
                Err(why) => result = result.and(Err(why)),
            }
        }
        result
    }

    /// Backs up a save if there is no backup of it as it is now.
    fn look_at_save(
        &self,
        console: Fingerprint,
        connection: &mut Connected,
        compared: &mut HashMap<SaveId, (u64, u64)>,
        id: SaveId,
    ) -> Result<(), SaveProblem> {
        let _turn = lock(&connection.turn);
        let client = &mut connection.client;
        let is_wanted = || self.settings.is_automatic(console);
        if !is_wanted() {
            return Err(SaveProblem::Cancelled);
        }
        let System { environment, run } = ask(client, Shared::system)?;
        if environment == Environment::EmuMmc(None) {
            // It could be another system each time, so there is no way to tell
            // what has changed, or which backups are old.
            return Ok(());
        }
        let revision = ask(client, |client| client.open_save(&id))?;
        let SaveId { title, user, kind, index } = id;
        let save = Save { console, environment, title, kind, user, index };
        let folders = Folders::new(self.settings.backup_folder()?.0);
        // Not kept open while files on this computer are read.
        match client.close_save() {
            // Then it is closed as well.
            Ok(()) | Err(RemoteError::Disconnected) => {}
            Err(e) => return Err(e.into()),
        }
        let is_same_system =
            environment == Environment::SysMmc || compared.get(&id) == Some(&(run, revision));
        let is_present = |_: &Path, m: &Manifest| m.revision == Some(revision);
        if is_same_system && folders.find_sound(&save, is_present)?.is_some() {
            return Ok(());
        }
        let options = Options { is_automatic: true, ..Options::default() };
        let made = self.back_up(console, client, id, options, |_, _| is_wanted())?;
        if environment == Environment::SysMmc {
            self.remember(console, Event::BackedUp { save: id, is_automatic: true });
            folders.thin(&save, KEPT, &made)?;
            return Ok(());
        }
        let new = check(&made).map_err(|damage| SaveProblem::Other(format!("{damage:?}")))?;
        let is_again = |folder: &Path, m: &Manifest| {
            folder != made && (m.revision, &m.folders, &m.files) == (new.revision, &new.folders, &new.files)
        };
        if folders.find_sound(&new.save, is_again)?.is_some() {
            folders.delete(&made)?;
        } else {
            self.remember(console, Event::BackedUp { save: id, is_automatic: true });
        }
        if new.revision == Some(revision) {
            compared.insert(id, (run, revision));
        }
        Ok(())
    }
}
