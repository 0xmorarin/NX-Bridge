//! Puts a backup back into a save.
//!
//! Everything is changed in one step at the end. Until then, the save on the
//! console stays as it was, however the restoring ends. What does not fit into one
//! step is refused.
//!
//! This is not part of any program yet. That a console keeps to what
//! [`SaveTarget`] asks for has not been tried.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use nxbridge_core::{Digest, RemoteError};

use crate::create::{BackupError, MAX_DEPTH, MAX_ITEMS, Options, SaveSource, walk};
use crate::manifest::{Manifest, Save};
use crate::store::{Damage, FILES, Folders, check};
use crate::{Environment, Kind};

const PIECE: usize = 32 * 1024;
/// Longest path in a save, in bytes.
const MAX_PATH: usize = 768;

/// How much a save can take, and whether it is safe from its title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// Content of the whole save.
    pub total: u64,
    /// Changes in one step.
    pub step: u64,
    /// Everything takes a multiple of this.
    pub block: u64,
    /// Whether it is known that the title cannot use its save as long as it is
    /// open for changes, and that nothing is kept if it was started all the same.
    pub is_exclusive: bool,
}

impl Room {
    /// Whether the numbers make sense. What is not known must not be guessed.
    fn is_known(&self) -> bool {
        self.block.is_power_of_two()
            && (512..=1 << 24).contains(&self.block)
            && self.step >= self.block
            && self.total >= self.block
    }
}

/// Which save is open, in which state. All of it has to stay the same from the
/// backup of what is in the save until its changes are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    /// As the console says now, and not what it was asked for.
    pub save: Save,
    /// Different after each start of the console.
    pub run: u64,
    pub revision: u64,
}

/// A save that can be changed.
///
/// There are two kinds of sessions. One can only read, and never sees what is not
/// kept for good. The other one, from [`begin`](Self::begin) on, sees the save
/// with its changes. Only [`commit`](Self::commit) keeps them, and they are lost
/// if the session, the connection, the console or this program ends before.
pub trait SaveTarget: SaveSource {
    /// What is open now.
    fn opened(&mut self) -> Result<Opened, RemoteError>;
    /// Ends any session with what it did not keep, and starts one that can only
    /// read.
    fn reopen(&mut self) -> Result<(), RemoteError>;
    /// Starts a session for changes. Fails if the title is not certain to be closed,
    /// or if anything differs from `expected`. Whoever asked calls
    /// [`abort`](Self::abort) after an error as well, as it may have got half way.
    fn begin(&mut self, expected: &Opened) -> Result<Room, RemoteError>;
    fn remove(&mut self, path: &str) -> Result<(), RemoteError>;
    fn make_folder(&mut self, path: &str) -> Result<(), RemoteError>;
    fn make_file(&mut self, path: &str, len: u64) -> Result<(), RemoteError>;
    fn write_at(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), RemoteError>;
    /// The console's hash of a file as this session sees it.
    fn digest(&mut self, path: &str) -> Result<Digest, RemoteError>;
    /// Keeps all changes at once. Fails without keeping any if the title is not
    /// certain to have been closed all the time, or if anything differs from
    /// `expected`. Whatever the answer is, only a new session tells what happened.
    fn commit(&mut self, expected: &Opened) -> Result<(), RemoteError>;
    /// Ends the session for changes, if there is one, and drops them. If the console
    /// cannot be reached, it does so by itself.
    fn abort(&mut self);
}

#[derive(Debug)]
pub enum RestoreError {
    /// The backup is not what it was when it was made.
    Damaged(Damage),
    /// The backup is of another console, system, title or user.
    OtherSave,
    /// It is not certain which system the console runs. One on the SD card can
    /// be a copy, or another one at the same place.
    UnknownSystem,
    /// It is not certain that the title cannot use the save meanwhile.
    NotExclusive,
    /// The console does not tell how much the save can take.
    UnknownRoom,
    /// Saves of this kind are not restored.
    Unsupported,
    /// What is in the save now could not be backed up.
    Before(BackupError),
    /// The changes do not fit into one step, or the save is too small.
    TooLarge {
        needed: u64,
        room: u64,
    },
    /// The console did not store what was sent.
    Different,
    Remote(RemoteError),
    Local(io::Error),
    Cancelled,
    /// The save is neither certain to be as before nor as in the backup. The
    /// folder has the backup of what was in it, if there was to be one.
    Unknown {
        before: Option<PathBuf>,
        why: RemoteError,
    },
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Damaged(e) => write!(f, "the backup is damaged: {e:?}"),
            Self::OtherSave => f.write_str("the backup is of another save"),
            Self::UnknownSystem => f.write_str("it is not certain which system the console runs"),
            Self::NotExclusive => f.write_str("the title might use its save meanwhile"),
            Self::UnknownRoom => f.write_str("it is not known how much the save can take"),
            Self::Unsupported => f.write_str("saves of this kind cannot be restored"),
            Self::Before(e) => write!(f, "the present save could not be backed up: {e}"),
            Self::TooLarge { needed, room } => {
                write!(f, "the backup is too large to be restored at once: {needed} of {room} bytes")
            }
            Self::Different => f.write_str("the console did not store the data correctly"),
            Self::Remote(e) => e.fmt(f),
            Self::Local(e) => write!(f, "could not read the backup: {e}"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Unknown { before, why } => {
                write!(f, "it is not known what the save contains now ({why})")?;
                before.as_ref().map_or(Ok(()), |folder| write!(f, "; before: {}", folder.display()))
            }
        }
    }
}

impl std::error::Error for RestoreError {}

impl From<RemoteError> for RestoreError {
    fn from(e: RemoteError) -> Self {
        Self::Remote(e)
    }
}

/// What a save contains: files with length and hash, and folders.
type Content = BTreeMap<String, Option<(u64, Digest)>>;

fn content_of(manifest: &Manifest) -> Content {
    let files = manifest.files.iter().map(|f| (f.path.clone(), Some((f.len, f.sha256))));
    files.chain(manifest.folders.iter().map(|f| (f.path.clone(), None))).collect()
}

/// Whether the save could have been left like this by a console: all is in a
/// folder that is listed, and nothing is listed twice.
fn is_possible(manifest: &Manifest) -> bool {
    let folders: HashSet<_> = manifest.folders.iter().map(|f| f.path.as_str()).collect();
    let files: HashSet<_> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    let is_place = |path: &str| {
        let Some((parent, name)) = path.rsplit_once('/') else { return false };
        !matches!(name, "" | "." | "..")
            && !path.contains('\0')
            && path.len() <= MAX_PATH
            && path.matches('/').count() <= MAX_DEPTH
            && (parent.is_empty() || folders.contains(parent))
    };
    folders.len() + files.len() == manifest.folders.len() + manifest.files.len()
        && folders.len() + files.len() <= MAX_ITEMS
        && folders.is_disjoint(&files)
        && folders.iter().chain(&files).all(|path| is_place(path))
}

/// What the save contains for good, from a new session that can only read.
///
/// Fails rather than telling what a session with changes sees, or what is in
/// another save.
fn read_kept<T: SaveTarget>(target: &mut T, was: &Opened, attempts: u32) -> Result<Content, RemoteError> {
    let mut read = || {
        // Nothing may be read if this fails.
        target.reopen()?;
        let before = target.opened()?;
        if (before.save, before.run) != (was.save, was.run) {
            return Err(RemoteError::Failed("the console was restarted".into()));
        }
        let content = read_content(target)?;
        if target.opened()? != before { Err(RemoteError::Changed) } else { Ok(content) }
    };
    let mut result = read();
    for _ in 0..attempts {
        if result.is_ok() {
            break;
        }
        result = read();
    }
    result
}

fn read_content<T: SaveTarget>(target: &mut T) -> Result<Content, RemoteError> {
    // Without another attempt, as changes would be lost with the connection.
    let items = walk(target, 0).map_err(|e| match e {
        BackupError::Remote(e) => e,
        e => RemoteError::Failed(e.to_string()),
    })?;
    let mut content = Content::new();
    for item in items {
        let file = if item.is_dir { None } else { Some((item.meta.len, target.digest(&item.path)?)) };
        content.insert(item.path, file);
    }
    Ok(content)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// What is in a folder comes before it.
    remove: Vec<String>,
    /// Folders come before what is in them.
    folders: Vec<String>,
    files: Vec<String>,
}

impl Plan {
    fn new(now: &Content, wanted: &Content) -> Self {
        let differs = |a: &Content, b: &Content| -> Vec<String> {
            a.iter().filter(|(path, item)| b.get(*path) != Some(item)).map(|(path, _)| path.clone()).collect()
        };
        let mut remove = differs(now, wanted);
        // A path sorts after the folders it is in.
        remove.reverse();
        let (files, folders) = differs(wanted, now).into_iter().partition(|path| wanted[path].is_some());
        Self { remove, folders, files }
    }

    fn is_empty(&self) -> bool {
        self.remove.is_empty() && self.folders.is_empty() && self.files.is_empty()
    }

    /// The most that the changes can take. How the console counts is not known, so
    /// each item takes one block more for its description.
    fn needed(&self, wanted: &Content, block: u64) -> u64 {
        let others = (self.remove.len() + self.folders.len()) as u64;
        let files = self.files.iter().filter_map(|path| wanted[path]);
        files.fold(others.saturating_mul(block), |sum, (len, _)| sum.saturating_add(space(len, block)))
    }
}

/// What a file of this length takes, with its description.
fn space(len: u64, block: u64) -> u64 {
    len.div_ceil(block).saturating_add(1).saturating_mul(block)
}

/// What came of restoring.
#[derive(Debug, PartialEq, Eq)]
pub struct Restored {
    /// The backup of what was in the save before, if there was to be one.
    pub before: Option<PathBuf>,
    /// False if the save was the same as the backup already.
    pub is_changed: bool,
}

/// Drops the changes unless they were committed.
struct Changes<'a, T: SaveTarget> {
    target: &'a mut T,
    is_done: bool,
}

impl<T: SaveTarget> Drop for Changes<'_, T> {
    fn drop(&mut self) {
        if !self.is_done {
            self.target.abort();
        }
    }
}

fn send_file<T: SaveTarget>(
    target: &mut T,
    path: &str,
    len: u64,
    from: &Path,
    mut report: impl FnMut(u64) -> Result<(), RestoreError>,
) -> Result<(), RestoreError> {
    let mut file = fs::File::open(from).map_err(RestoreError::Local)?;
    let mut buf = vec![0; PIECE];
    let mut offset = 0;
    target.make_file(path, len)?;
    while offset < len {
        report(0)?;
        let most = (len - offset).min(PIECE as u64) as usize;
        let n = file.read(&mut buf[..most]).map_err(RestoreError::Local)?;
        if n == 0 {
            return Err(RestoreError::Damaged(Damage::Different(path.into())));
        }
        target.write_at(path, offset, &buf[..n])?;
        offset += n as u64;
        report(n as u64)?;
    }
    Ok(())
}

impl Folders {
    /// Makes `save`, which `target` reaches, the same as the backup in the folder
    /// `backup`. If the user wants it, what is in it is backed up first, and nothing
    /// is changed unless that backup is sound. Otherwise what is in it is lost.
    ///
    /// Unless the error is [`RestoreError::Unknown`], the save is as before after
    /// an error. `progress` gets the bytes sent and their total, and returns
    /// whether to go on. The title may be started again at any time, which ends
    /// this.
    pub fn restore<T: SaveTarget>(
        &self,
        save: Save,
        target: &mut T,
        backup: &Path,
        is_backed_up: bool,
        options: Options,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<Restored, RestoreError> {
        let manifest = check(backup).map_err(RestoreError::Damaged)?;
        if !is_possible(&manifest) {
            return Err(RestoreError::Damaged(Damage::Manifest));
        }
        if manifest.save != save {
            return Err(RestoreError::OtherSave);
        }
        // Where it is stored does not tell a system on the SD card from its copies.
        if save.environment != Environment::SysMmc {
            return Err(RestoreError::UnknownSystem);
        }
        if !matches!(save.kind, Kind::Account | Kind::Device) {
            return Err(RestoreError::Unsupported);
        }

        let wanted = content_of(&manifest);
        let (before, revision, now) = if is_backed_up {
            let made = self.create(save, target, options, |_, _| progress(0, 0));
            let (folder, made) = made.map_err(|e| match e {
                BackupError::Cancelled => RestoreError::Cancelled,
                e => RestoreError::Before(e),
            })?;
            // Without it, changes since the backup could not be noticed.
            let revision = made.revision.ok_or(RestoreError::Before(BackupError::Unsupported))?;
            (Some(folder), revision, content_of(&made))
        } else {
            target.reopen()?;
            let opened = target.opened()?;
            if opened.save != save {
                return Err(RestoreError::OtherSave);
            }
            (None, opened.revision, read_content(target)?)
        };
        let plan = Plan::new(&now, &wanted);
        if plan.is_empty() {
            return Ok(Restored { before, is_changed: false });
        }

        target.reopen()?;
        let opened = target.opened()?;
        if opened.save != save {
            return Err(RestoreError::OtherSave);
        }
        // It is what was just read.
        if opened.revision != revision {
            return Err(RemoteError::Changed.into());
        }
        // Ends the session after an error of `begin` as well.
        let mut changes = Changes { target, is_done: false };
        let room = changes.target.begin(&opened)?;
        if !room.is_exclusive {
            return Err(RestoreError::NotExclusive);
        }
        if !room.is_known() {
            return Err(RestoreError::UnknownRoom);
        }
        let block = room.block;
        let total = wanted
            .values()
            .fold(0u64, |sum, item| sum.saturating_add(item.map_or(block, |(len, _)| space(len, block))));
        for (needed, room) in [(total, room.total), (plan.needed(&wanted, block), room.step)] {
            if needed > room {
                return Err(RestoreError::TooLarge { needed, room });
            }
        }
        for path in &plan.remove {
            changes.target.remove(path)?;
        }
        for path in &plan.folders {
            changes.target.make_folder(path)?;
        }
        let files: Vec<_> = manifest.files.iter().filter(|f| plan.files.contains(&f.path)).collect();
        let to_send = files.iter().map(|f| f.len).sum();
        let mut sent = 0;
        let mut report = |n| {
            sent += n;
            if progress(sent, to_send) { Ok(()) } else { Err(RestoreError::Cancelled) }
        };
        for f in files {
            send_file(changes.target, &f.path, f.len, &backup.join(FILES).join(&f.stored), &mut report)?;
        }
        if read_content(changes.target)? != wanted {
            return Err(RestoreError::Different);
        }
        report(0)?;
        if changes.target.opened()? != opened {
            return Err(RemoteError::Changed.into());
        }

        let committed = changes.target.commit(&opened);
        changes.is_done = true;
        let target = &mut *changes.target;
        // This is never tried again, as it may have happened. Whatever the answer
        // was, only the save itself tells.
        let found = read_kept(target, &opened, options.transfer.max_retries);
        if found.is_err() {
            target.abort();
        }
        match (found, committed) {
            (Ok(found), _) if found == wanted => Ok(Restored { before, is_changed: true }),
            (Ok(found), Err(why)) if found == now => Err(why.into()),
            (Ok(_), Ok(())) => {
                Err(RestoreError::Unknown { before, why: RemoteError::Failed("different content".into()) })
            }
            (Err(why), _) | (Ok(_), Err(why)) => Err(RestoreError::Unknown { before, why }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(items: &[(&str, Option<u64>)]) -> Content {
        items.iter().map(|(path, len)| ((*path).into(), len.map(|len| (len, Digest::default())))).collect()
    }

    #[test]
    fn only_differences_are_changed() {
        let now = content(&[("/a", Some(1)), ("/b", None), ("/b/c", Some(2)), ("/b/d", None), ("/e", None)]);
        let wanted =
            content(&[("/a", Some(1)), ("/b", Some(5)), ("/e", None), ("/e/f", None), ("/e/f/g", Some(9))]);
        let plan = Plan::new(&now, &wanted);
        assert_eq!(plan.remove, ["/b/d", "/b/c", "/b"]);
        assert_eq!(plan.folders, ["/e/f"]);
        assert_eq!(plan.files, ["/b", "/e/f/g"]);
        // Four items without content, and two files of two and three blocks.
        assert_eq!(plan.needed(&wanted, 4), 4 * 4 + 12 + 16);
        assert!(Plan::new(&now, &now).is_empty());
    }

    #[test]
    fn huge_lengths_do_not_overflow() {
        let wanted = content(&[("/a", Some(u64::MAX)), ("/b", Some(u64::MAX))]);
        assert_eq!(Plan::new(&Content::new(), &wanted).needed(&wanted, 16384), u64::MAX);
    }
}
