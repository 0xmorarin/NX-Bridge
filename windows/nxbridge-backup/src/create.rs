use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use nxbridge_core::{DownloadError, Meta, Page, Remote, RemoteError, Volume, download, list, retrying};

use crate::manifest::{File, Folder, Manifest, Save};
use crate::names::Names;
use crate::store::{Damage, Folders, Incoming};
use crate::system::free_space;

/// Most files and folders in one save, which bounds the memory used.
pub(crate) const MAX_ITEMS: usize = 65_536;
/// Most folders inside each other.
pub(crate) const MAX_DEPTH: usize = 32;
/// Room that a file can take on this computer in addition to its content.
const OVERHEAD: u64 = 64 * 1024;

/// One save on a console, opened for reading. Its paths start with `/`.
pub trait SaveSource: Remote {
    /// A number that changes when the game writes the save, or `None` if the
    /// console does not tell.
    fn revision(&mut self) -> Result<Option<u64>, RemoteError>;
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub transfer: nxbridge_core::Options,
    /// How often to start again if the save changes while it is read.
    pub attempts: u32,
    /// Whether the backup is made without being asked for.
    pub is_automatic: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { transfer: nxbridge_core::Options::default(), attempts: 3, is_automatic: false }
    }
}

#[derive(Debug)]
pub enum BackupError {
    Remote(RemoteError),
    Local(io::Error),
    /// This computer lacks the space.
    NoSpace,
    /// The save changed during every attempt.
    KeepsChanging,
    /// What was stored is not what was received.
    Corrupt,
    /// The save has too many files, or names that make no sense.
    Unsupported,
    Cancelled,
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Remote(e) => e.fmt(f),
            Self::Local(e) => write!(f, "could not write the backup: {e}"),
            Self::NoSpace => f.write_str("there is not enough space for the backup"),
            Self::KeepsChanging => f.write_str("the save keeps changing"),
            Self::Corrupt => f.write_str("the stored backup does not match the received data"),
            Self::Unsupported => f.write_str("the save has too many files or unusable names"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<io::Error> for BackupError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::NoSpace,
            _ => Self::Local(e),
        }
    }
}

impl From<RemoteError> for BackupError {
    fn from(e: RemoteError) -> Self {
        Self::Remote(e)
    }
}

/// Tells how much has been read, and stops when asked to.
struct Watched<'a, S, F> {
    source: &'a mut S,
    progress: F,
    done: u64,
    total: u64,
    is_cancelled: bool,
}

impl<S: Remote, F: FnMut(u64, u64) -> bool> Watched<'_, S, F> {
    fn report(&mut self) -> Result<(), RemoteError> {
        self.is_cancelled |= !(self.progress)(self.done, self.total);
        if self.is_cancelled { Err(RemoteError::Failed("cancelled".into())) } else { Ok(()) }
    }
}

impl<S: Remote, F: FnMut(u64, u64) -> bool> Remote for Watched<'_, S, F> {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.report()?;
        self.source.stat(path)
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.report()?;
        let n = self.source.read_at(path, version, offset, buf)?;
        self.done += n as u64;
        Ok(n)
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        self.source.volume()
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        self.report()?;
        self.source.list_page(path, first)
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.report()?;
        self.source.reconnect()
    }
}

/// A file or folder of the save.
#[derive(PartialEq)]
pub(crate) struct Item {
    pub path: String,
    stored: String,
    pub is_dir: bool,
    pub meta: Meta,
}

/// Finds everything in the save. Folders come before what they contain.
pub(crate) fn walk<R: Remote>(remote: &mut R, retries: u32) -> Result<Vec<Item>, BackupError> {
    let mut items: Vec<Item> = Vec::new();
    let mut waiting = vec![(String::new(), String::new(), 0)];
    while let Some((path, stored, depth)) = waiting.pop() {
        let mut entries = list(remote, if path.is_empty() { "/" } else { &path }, retries)?;
        // The names given to them must not depend on the console's order.
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let mut names = Names::default();
        for entry in entries {
            let is_name = !matches!(entry.name.as_str(), "" | "." | "..") && !entry.name.contains('/');
            if !is_name || items.len() == MAX_ITEMS || depth == MAX_DEPTH {
                return Err(BackupError::Unsupported);
            }
            let item = Item {
                path: format!("{path}/{}", entry.name),
                stored: format!("{stored}{}", names.give(&entry.name)),
                is_dir: entry.is_dir,
                meta: entry.meta,
            };
            if item.is_dir {
                waiting.push((item.path.clone(), format!("{}/", item.stored), depth + 1));
            }
            items.push(item);
        }
    }
    Ok(items)
}

fn total_len(items: &[Item]) -> Option<u64> {
    items.iter().filter(|i| !i.is_dir).try_fold(0u64, |sum, i| sum.checked_add(i.meta.len))
}

/// Receives the save once. Returns `None` if it changed meanwhile.
fn receive<S: SaveSource, F: FnMut(u64, u64) -> bool>(
    remote: &mut Watched<'_, S, F>,
    save: Save,
    to: &Path,
    options: Options,
) -> Result<Option<Manifest>, BackupError> {
    let retries = options.transfer.max_retries;
    let revision = retrying(remote.source, retries, S::revision)?;
    let items = match walk(remote, retries) {
        Err(BackupError::Remote(RemoteError::Changed | RemoteError::NotFound)) => return Ok(None),
        items => items?,
    };
    let total = total_len(&items).ok_or(BackupError::NoSpace)?;
    if total.saturating_add(OVERHEAD * (items.len() as u64 + 1)) > free_space(to)? {
        return Err(BackupError::NoSpace);
    }
    (remote.done, remote.total) = (0, total);
    let created = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let is_automatic = options.is_automatic;
    let mut manifest =
        Manifest { save, created, is_automatic, revision, folders: Vec::new(), files: Vec::new() };
    for Item { path, stored, is_dir, meta } in &items {
        let (path, stored) = (path.clone(), stored.clone());
        if *is_dir {
            fs::create_dir(to.join(&stored))?;
            manifest.folders.push(Folder { path, stored });
            continue;
        }
        let report = match download(remote, &path, &to.join(&stored), options.transfer) {
            Err(DownloadError::SourceChanged | DownloadError::Remote(RemoteError::NotFound)) => {
                return Ok(None);
            }
            Err(DownloadError::Remote(e)) => return Err(e.into()),
            Err(DownloadError::Local(e)) => return Err(e.into()),
            // Two names that are the same to Windows.
            Err(DownloadError::DestinationExists) => return Err(BackupError::Unsupported),
            Err(DownloadError::Corrupt) => return Err(BackupError::Corrupt),
            Ok(report) => report,
        };
        if report.len != meta.len {
            return Ok(None);
        }
        manifest.files.push(File { path, stored, len: report.len, sha256: report.sha256 });
    }
    let after = match walk(remote, retries) {
        Err(BackupError::Remote(RemoteError::Changed | RemoteError::NotFound)) => return Ok(None),
        after => after?,
    };
    let is_same = after == items && retrying(remote.source, retries, S::revision)? == revision;
    Ok(is_same.then_some(manifest))
}

impl Folders {
    /// Makes a backup of `save`, which `source` reads, and returns its folder.
    ///
    /// Existing backups are never touched, and on any error nothing new is left.
    /// `progress` gets the bytes read and their total, and returns whether to go on.
    pub fn create<S: SaveSource>(
        &self,
        save: Save,
        source: &mut S,
        options: Options,
        progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<(std::path::PathBuf, Manifest), BackupError> {
        let incoming: Incoming = self.begin()?;
        let mut remote = Watched { source, progress, done: 0, total: 0, is_cancelled: false };
        for _ in 0..options.attempts {
            incoming.restart()?;
            let received = receive(&mut remote, save, &incoming.files(), options);
            if remote.is_cancelled {
                return Err(BackupError::Cancelled);
            }
            if let Some(manifest) = received? {
                let folder = incoming.finish(self, &manifest).map_err(|damage| match damage {
                    Damage::Local(e) => e.into(),
                    _ => BackupError::Corrupt,
                })?;
                return Ok((folder, manifest));
            }
        }
        Err(BackupError::KeepsChanging)
    }
}
