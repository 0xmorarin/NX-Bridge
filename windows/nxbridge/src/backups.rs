//! Backups are made by the program that is connected to the consoles. Other
//! programs of the same user ask it for them, with one line of text:
//!
//! - `saves <console>` is answered by the system the console runs, a line for
//!   each save, and `end`.
//! - `back-up <console> <save>` is answered by lines with the progress, and at
//!   last `done <folder>`. Going away meanwhile cancels it.
//! - `traffic <console>` is answered by the number of bytes that were received and
//!   sent on the connection, whatever else is going on.
//! - `automatic <console>` is answered by `done` if nothing went wrong with the
//!   latest automatic backups.
//!
//! Either can end with `error <word>` instead.

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use nxbridge_backup::{
    BackupError, ConsoleSave, Environment, Folders, Options, Save, environment_of, environment_words,
    kind_of, kind_word,
};
use nxbridge_core::tls::{Fingerprint, TlsConnector};
use nxbridge_core::{Connect, RemoteError, SaveId, SaveInfo, Saves, retrying};

use crate::pipe::{self, Listener};
use crate::status_file::fingerprint_of;
use crate::{Activity, Event, Settings, Shared, Traffic};

const NAME: &str = "NX Bridge backups";
/// Longer than any line, which bounds the memory used.
const MAX_LINE: u64 = 128 * 1024;
/// Time between two lines with the progress.
const PROGRESS: Duration = Duration::from_millis(100);

/// Why there is no list of saves or no backup. Each program says it in the
/// user's language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveProblem {
    /// The program that makes backups is not running.
    NotRunning,
    NotConnected,
    /// The connection was lost on the way.
    Disconnected,
    /// The console does not offer its saves.
    NoSaves,
    /// The title of the save is running or suspended.
    Running,
    NotFound,
    KeepsChanging,
    NoSpace,
    Corrupt,
    Unsupported,
    Cancelled,
    /// Something exists at the place where a file should go.
    Exists,
    /// The answer was lost, so nobody can tell whether it was done.
    Unknown,
    /// Something was deleted only in part.
    Partial,
    Other(String),
}

const WORDS: [(&str, SaveProblem); 14] = [
    ("not-running", SaveProblem::NotRunning),
    ("not-connected", SaveProblem::NotConnected),
    ("disconnected", SaveProblem::Disconnected),
    ("no-saves", SaveProblem::NoSaves),
    ("running", SaveProblem::Running),
    ("not-found", SaveProblem::NotFound),
    ("keeps-changing", SaveProblem::KeepsChanging),
    ("no-space", SaveProblem::NoSpace),
    ("corrupt", SaveProblem::Corrupt),
    ("unsupported", SaveProblem::Unsupported),
    ("cancelled", SaveProblem::Cancelled),
    ("exists", SaveProblem::Exists),
    ("unknown", SaveProblem::Unknown),
    ("partial", SaveProblem::Partial),
];

impl SaveProblem {
    pub(crate) fn words(&self) -> String {
        match (WORDS.iter().find(|(_, p)| p == self), self) {
            (Some((word, _)), _) => (*word).into(),
            (None, Self::Other(why)) => format!("other {}", why.replace(['\r', '\n'], " ")),
            (None, _) => unreachable!("all others are listed"),
        }
    }

    pub(crate) fn of(words: &str) -> Self {
        let known = WORDS.iter().find(|(word, _)| *word == words);
        known.map_or_else(
            || Self::Other(words.strip_prefix("other ").unwrap_or(words).into()),
            |(_, problem)| problem.clone(),
        )
    }
}

impl From<RemoteError> for SaveProblem {
    fn from(e: RemoteError) -> Self {
        match e {
            RemoteError::Disconnected => Self::Disconnected,
            RemoteError::Corrupt => Self::Corrupt,
            RemoteError::Changed => Self::KeepsChanging,
            RemoteError::NotFound => Self::NotFound,
            RemoteError::Busy => Self::Running,
            RemoteError::NoSaves => Self::NoSaves,
            RemoteError::Failed(why) => Self::Other(why),
            RemoteError::AlreadyExists => Self::Exists,
            RemoteError::Unknown => Self::Unknown,
            RemoteError::Partial => Self::Partial,
            e @ (RemoteError::NoSpace | RemoteError::NotEmpty) => Self::Other(e.to_string()),
        }
    }
}

impl From<BackupError> for SaveProblem {
    fn from(e: BackupError) -> Self {
        match e {
            BackupError::Remote(e) => e.into(),
            BackupError::Local(e) => e.into(),
            BackupError::NoSpace => Self::NoSpace,
            BackupError::KeepsChanging => Self::KeepsChanging,
            BackupError::Corrupt => Self::Corrupt,
            BackupError::Unsupported => Self::Unsupported,
            BackupError::Cancelled => Self::Cancelled,
        }
    }
}

impl From<io::Error> for SaveProblem {
    fn from(e: io::Error) -> Self {
        Self::Other(e.to_string())
    }
}

/// Writes a save as words.
pub(crate) struct Words<'a>(pub &'a SaveId);

impl fmt::Display for Words<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let SaveId { title, user, kind, index } = self.0;
        write!(f, "{title:016x} {} {user:032x} {index}", kind_word(*kind))
    }
}

/// Reads what [`Words`] wrote, and leaves what follows.
pub(crate) fn save_of<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<SaveId> {
    let title = u64::from_str_radix(words.next()?, 16).ok()?;
    let kind = kind_of(words.next()?)?;
    let user = u128::from_str_radix(words.next()?, 16).ok()?;
    Some(SaveId { title, user, kind, index: words.next()?.parse().ok()? })
}

fn read_line(from: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    from.take(MAX_LINE).read_line(&mut line)?;
    match line.strip_suffix('\n') {
        Some(line) => Ok(line.into()),
        None => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

#[derive(Clone)]
pub(crate) struct Connected {
    /// Another one after each time the console was offered.
    pub id: u64,
    pub client: Shared<TlsConnector>,
    /// Held while something is done with the saves, as a console has one open at
    /// a time.
    pub turn: Arc<Mutex<()>>,
}

#[derive(Default)]
struct Consoles {
    count: u64,
    connected: HashMap<Fingerprint, Connected>,
}

/// Lets other programs of this user see and back up the saves of the consoles
/// this one is connected to.
#[derive(Clone)]
pub struct BackupService {
    pub(crate) settings: Arc<Settings>,
    consoles: Arc<Mutex<Consoles>>,
    /// What went wrong with the latest automatic backups.
    pub(crate) failures: Arc<Mutex<HashMap<Fingerprint, SaveProblem>>>,
}

/// Ends the use of a connection for backups when dropped. One that is being
/// made goes on until it is done or the connection fails.
pub struct Offer {
    consoles: Arc<Mutex<Consoles>>,
    console: Fingerprint,
    id: u64,
}

/// The console may have ended a connection that was not used for a while.
pub(crate) fn ask<C: Connect, T>(
    client: &mut Shared<C>,
    question: impl FnMut(&mut Shared<C>) -> Result<T, RemoteError>,
) -> Result<T, RemoteError> {
    retrying(client, Options::default().transfer.max_retries, question)
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Offer {
    fn drop(&mut self) {
        let mut consoles = lock(&self.consoles);
        if consoles.connected.get(&self.console).is_some_and(|c| c.id == self.id) {
            consoles.connected.remove(&self.console);
        }
    }
}

impl BackupService {
    pub fn new(settings: Arc<Settings>) -> Self {
        Self { settings, consoles: Arc::default(), failures: Arc::default() }
    }

    /// Makes the saves of a console available.
    pub fn offer(&self, console: Fingerprint, client: Shared<TlsConnector>) -> Offer {
        let mut consoles = lock(&self.consoles);
        consoles.count += 1;
        let id = consoles.count;
        consoles.connected.insert(console, Connected { id, client, turn: Arc::default() });
        Offer { consoles: self.consoles.clone(), console, id }
    }

    pub(crate) fn connected(&self) -> Vec<(Fingerprint, Connected)> {
        lock(&self.consoles).connected.iter().map(|(console, c)| (*console, c.clone())).collect()
    }

    /// Answers other programs from now on, as long as this one runs.
    pub fn start(&self) -> io::Result<()> {
        self.start_as(NAME)
    }

    pub fn start_as(&self, name: &str) -> io::Result<()> {
        let mut listener = Listener::new(name)?;
        let service = self.clone();
        thread::spawn(move || {
            if let Ok((root, _)) = service.settings.backup_folder() {
                let _ = Folders::new(root).remove_interrupted();
            }
        });
        let service = self.clone();
        thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok(pipe) => {
                        let service = service.clone();
                        thread::spawn(move || service.answer(&pipe));
                    }
                    Err(_) => thread::sleep(PROGRESS),
                }
            }
        });
        Ok(())
    }

    /// If the other program is gone, there is nobody to tell.
    fn answer(&self, pipe: &File) {
        let Ok(line) = read_line(&mut BufReader::new(pipe)) else { return };
        let mut out = BufWriter::new(pipe);
        if let Err(problem) = self.carry_out(&line, &mut out) {
            let _ = writeln!(out, "error {}", problem.words());
        }
        // Closing the pipe discards what has not been read yet.
        let _ = out.flush().and_then(|()| pipe.sync_all());
    }

    fn carry_out(&self, line: &str, out: &mut impl Write) -> Result<(), SaveProblem> {
        let nonsense = || SaveProblem::Other("the request makes no sense".into());
        let mut words = line.split(' ');
        let request = words.next();
        let console = words.next().and_then(fingerprint_of).ok_or_else(nonsense)?;
        if request == Some("automatic") {
            if let Some(failure) = lock(&self.failures).get(&console) {
                return Err(failure.clone());
            }
            writeln!(out, "done")?;
            return Ok(());
        }
        let (mut client, turn) = {
            let consoles = lock(&self.consoles);
            let connected = consoles.connected.get(&console).ok_or(SaveProblem::NotConnected)?;
            (connected.client.clone(), connected.turn.clone())
        };
        if request == Some("traffic") {
            let Traffic { received, sent } = client.traffic();
            return Ok(writeln!(out, "{received} {sent}")?);
        }
        #[cfg(feature = "writing")]
        if let Some(result) = crate::trash::carry_out(request, &mut words, &mut client, out) {
            return result;
        }
        let _turn = lock(&turn);
        match request {
            Some("saves") => {
                writeln!(out, "{}", environment_words(ask(&mut client, Shared::system)?.environment))?;
                for SaveInfo { id, size } in ask(&mut client, Shared::saves)? {
                    writeln!(out, "{} {size}", Words(&id))?;
                }
                writeln!(out, "end")?;
            }
            Some("back-up") => {
                let id = save_of(&mut words).ok_or_else(nonsense)?;
                let mut told: Option<Instant> = None;
                let progress = |done, total| {
                    if told.is_some_and(|t| t.elapsed() < PROGRESS) {
                        return true;
                    }
                    told = Some(Instant::now());
                    // Fails if the other program is gone.
                    writeln!(out, "progress {done} {total}").and_then(|()| out.flush()).is_ok()
                };
                let result = self.back_up(console, &mut client, id, Options::default(), progress);
                match &result {
                    Ok(_) => self.remember(console, Event::BackedUp { save: id, is_automatic: false }),
                    Err(SaveProblem::Cancelled) => {}
                    Err(why) => self.remember(console, Event::Failed { save: Some(id), why: why.clone() }),
                }
                let folder = result?;
                writeln!(out, "done {}", folder.display())?;
            }
            _ => return Err(nonsense()),
        }
        Ok(())
    }

    /// A backup is as good without it.
    pub(crate) fn remember(&self, console: Fingerprint, event: Event) {
        let _ = self.settings.add_activity(&[Activity::now(console, event)]);
    }

    pub(crate) fn back_up(
        &self,
        console: Fingerprint,
        client: &mut Shared<TlsConnector>,
        id: SaveId,
        options: Options,
        progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<PathBuf, SaveProblem> {
        let SaveId { title, user, kind, index } = id;
        let system = ask(client, Shared::system)?;
        let save = Save { console, environment: system.environment, title, kind, user, index };
        let (root, _) = self.settings.backup_folder()?;
        let mut source = ConsoleSave::new(client, id, system);
        let (folder, _) = Folders::new(root).create(save, &mut source, options, progress)?;
        Ok(folder)
    }
}

/// Asks a [`BackupService`] in another program.
pub struct BackupClient {
    name: String,
}

impl Default for BackupClient {
    fn default() -> Self {
        Self::of(NAME)
    }
}

impl BackupClient {
    pub fn of(name: &str) -> Self {
        Self { name: name.into() }
    }

    pub(crate) fn ask(&self, request: &str) -> Result<BufReader<File>, SaveProblem> {
        let mut pipe = pipe::connect(&self.name).map_err(|_| SaveProblem::NotRunning)?;
        // It may end at any time.
        writeln!(pipe, "{request}").map_err(|_| SaveProblem::NotRunning)?;
        Ok(BufReader::new(pipe))
    }

    /// The next line that is no error.
    pub(crate) fn next(answer: &mut BufReader<File>) -> Result<String, SaveProblem> {
        let line = read_line(answer).map_err(|_| SaveProblem::NotRunning)?;
        match line.strip_prefix("error ") {
            Some(words) => Err(SaveProblem::of(words)),
            None => Ok(line),
        }
    }

    /// How much has been transferred, whatever else is going on.
    pub fn traffic(&self, console: Fingerprint) -> Result<Traffic, SaveProblem> {
        let line = Self::next(&mut self.ask(&format!("traffic {console:?}"))?)?;
        let traffic = line.split_once(' ').and_then(|(received, sent)| {
            Some(Traffic { received: received.parse().ok()?, sent: sent.parse().ok()? })
        });
        traffic.ok_or_else(|| SaveProblem::Other("the answer makes no sense".into()))
    }

    /// The system that the console runs, and its saves.
    pub fn saves(&self, console: Fingerprint) -> Result<(Environment, Vec<SaveInfo>), SaveProblem> {
        let nonsense = || SaveProblem::Other("the answer makes no sense".into());
        let mut answer = self.ask(&format!("saves {console:?}"))?;
        let environment = environment_of(&Self::next(&mut answer)?).ok_or_else(nonsense)?;
        let mut saves = Vec::new();
        loop {
            let line = Self::next(&mut answer)?;
            if line == "end" {
                return Ok((environment, saves));
            }
            let mut words = line.split(' ');
            let id = save_of(&mut words).ok_or_else(nonsense)?;
            let size = words.next().and_then(|w| w.parse().ok()).ok_or_else(nonsense)?;
            saves.push(SaveInfo { id, size });
        }
    }

    /// Fails if something went wrong with the latest automatic backups.
    pub fn automatic(&self, console: Fingerprint) -> Result<(), SaveProblem> {
        Self::next(&mut self.ask(&format!("automatic {console:?}"))?).map(drop)
    }

    /// Makes a backup and returns its folder. `progress` gets the bytes read and
    /// their total from time to time, and returns whether to go on.
    pub fn back_up(
        &self,
        console: Fingerprint,
        save: &SaveId,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<PathBuf, SaveProblem> {
        let mut answer = self.ask(&format!("back-up {console:?} {}", Words(save)))?;
        loop {
            let line = Self::next(&mut answer)?;
            if let Some(folder) = line.strip_prefix("done ") {
                return Ok(folder.into());
            }
            let numbers = line.strip_prefix("progress ").and_then(|l| l.split_once(' '));
            let numbers = numbers.and_then(|(done, total)| Some((done.parse().ok()?, total.parse().ok()?)));
            let Some((done, total)) = numbers else {
                return Err(SaveProblem::Other("the answer makes no sense".into()));
            };
            if !progress(done, total) {
                return Err(SaveProblem::Cancelled);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_read_as_they_were_written() {
        for (_, problem) in &WORDS {
            assert_eq!(SaveProblem::of(&problem.words()), *problem);
        }
        let other = SaveProblem::Other("a\nb".into());
        assert_eq!(SaveProblem::of(&other.words()), SaveProblem::Other("a b".into()));
        for kind in nxbridge_core::SaveKind::ALL {
            let save = SaveId { title: 0x0100_0000_0001_0000, user: 5 << 100, kind, index: 9 };
            assert_eq!(save_of(&mut Words(&save).to_string().split(' ')), Some(save));
        }
        for bad in ["", "1", "1 account", "1 none 2 3", "1 account 2 x", "g account 2 3", "1 account 2 65536"]
        {
            assert_eq!(save_of(&mut bad.split(' ')), None, "{bad}");
        }
    }
}
