//! The folder with all backups.
//!
//! Backups are in `<console>/<title>/<time>`. What is being received is in
//! `.incomplete`, next to a file that its program keeps open: without that, or
//! if others can delete it, the program has ended early.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write as _};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nxbridge_core::{Digest, Environment};
use sha2::{Digest as _, Sha256};

use crate::manifest::{Manifest, Save};
use crate::system::{local_time, move_new};

const INCOMPLETE: &str = ".incomplete";
const MANIFEST: &str = "manifest.txt";
pub(crate) const FILES: &str = "files";
/// Far more than a manifest with all files that a save can have.
const MAX_MANIFEST: u64 = 256 * 1024 * 1024;

/// What is wrong with a backup.
#[derive(Debug)]
pub enum Damage {
    /// The description is missing or damaged, so nothing else can be checked.
    Manifest,
    /// A file or folder is missing.
    Missing(String),
    /// A file does not have the content that was backed up.
    Different(String),
    /// Something is there that was not backed up.
    Extra(PathBuf),
    /// Something could not be read.
    Local(io::Error),
}

impl From<io::Error> for Damage {
    fn from(e: io::Error) -> Self {
        Self::Local(e)
    }
}

/// A backup as found in the folder. Its files have not been [checked](check).
#[derive(Debug)]
pub struct Backup {
    pub folder: PathBuf,
    pub content: Result<Manifest, Damage>,
}

/// Where backups are kept.
pub struct Folders {
    root: PathBuf,
}

/// Creates a folder in one that exists. One that is there already must not be a
/// link, which could lead anywhere.
fn ensure_folder(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                return Ok(());
            }
            let why = format!("{} is not a folder", path.display());
            Err(io::Error::new(io::ErrorKind::NotADirectory, why))
        }
        result => result,
    }
}

/// The folders in a folder, without links, or none if it does not exist.
fn folders_in(path: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut folders = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            folders.push(entry.path());
        }
    }
    folders.sort();
    Ok(folders)
}

fn hash(path: &Path) -> io::Result<(u64, Digest)> {
    let mut file = fs::File::open(path)?;
    let (mut hasher, mut buf, mut len) = (Sha256::new(), vec![0; 256 * 1024], 0);
    loop {
        match file.read(&mut buf)? {
            0 => return Ok((len, hasher.finalize().into())),
            n => {
                hasher.update(&buf[..n]);
                len += n as u64;
            }
        }
    }
}

fn read_manifest(folder: &Path) -> Result<Manifest, Damage> {
    let path = folder.join(MANIFEST);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Damage::Manifest),
        Err(e) => return Err(e.into()),
        Ok(m) if !m.is_file() || m.len() > MAX_MANIFEST => return Err(Damage::Manifest),
        Ok(_) => {}
    }
    let text = String::from_utf8(fs::read(path)?).map_err(|_| Damage::Manifest)?;
    Manifest::read(&text).ok_or(Damage::Manifest)
}

/// Reads a whole backup and compares it with its description.
pub fn check(folder: &Path) -> Result<Manifest, Damage> {
    let manifest = read_manifest(folder)?;
    let files: HashMap<_, _> = manifest.files.iter().map(|f| (f.stored.as_str(), f)).collect();
    let folders: HashSet<_> = manifest.folders.iter().map(|f| f.stored.as_str()).collect();
    if files.len() + folders.len() != manifest.files.len() + manifest.folders.len() {
        return Err(Damage::Manifest);
    }
    let root = folder.join(FILES);
    match fs::symlink_metadata(&root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Damage::Missing(FILES.into())),
        Ok(about) if !about.is_dir() => return Err(Damage::Extra(root)),
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let mut found = HashSet::new();
    let mut waiting = vec![(root.clone(), String::new())];
    while let Some((path, prefix)) = waiting.pop() {
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let stored = entry.file_name().to_str().map(|name| format!("{prefix}{name}"));
            // Links are neither.
            let is_known = stored.as_deref().is_some_and(|s| {
                kind.is_dir() && folders.contains(s) || kind.is_file() && files.contains_key(s)
            });
            let Some(stored) = stored.filter(|_| is_known) else {
                return Err(Damage::Extra(entry.path()));
            };
            if kind.is_dir() {
                waiting.push((entry.path(), format!("{stored}/")));
            }
            found.insert(stored);
        }
    }
    for f in &manifest.folders {
        if !found.contains(&f.stored) {
            return Err(Damage::Missing(f.path.clone()));
        }
    }
    for f in &manifest.files {
        if !found.contains(&f.stored) {
            return Err(Damage::Missing(f.path.clone()));
        }
        if hash(&root.join(&f.stored))? != (f.len, f.sha256) {
            return Err(Damage::Different(f.path.clone()));
        }
    }
    Ok(manifest)
}

/// A backup that is being received. Unless it is [finished](Self::finish),
/// nothing is left of it.
pub(crate) struct Incoming {
    folder: PathBuf,
    lock_path: PathBuf,
    lock: Option<fs::File>,
}

impl Incoming {
    /// The folder for the files.
    pub fn files(&self) -> PathBuf {
        self.folder.join(FILES)
    }

    /// Forgets what was received so far.
    pub fn restart(&self) -> io::Result<()> {
        if self.files().try_exists()? {
            fs::remove_dir_all(self.files())?;
        }
        fs::create_dir(self.files())
    }

    /// Checks everything once more and makes the backup appear.
    pub fn finish(self, folders: &Folders, manifest: &Manifest) -> Result<PathBuf, Damage> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(self.folder.join(MANIFEST))?;
        file.write_all(manifest.write().as_bytes())?;
        file.sync_all()?;
        drop(file);
        if check(&self.folder)? != *manifest {
            return Err(Damage::Manifest);
        }
        let parent = folders.for_save(&manifest.save)?;
        let time = local_time(manifest.created).unwrap_or_else(|| manifest.created.to_string());
        let mut path = parent.join(&time);
        for n in 2.. {
            match move_new(&self.folder, &path) {
                // Windows does not always say the same for folders.
                Err(_) if fs::symlink_metadata(&path).is_ok() => path = parent.join(format!("{time} ({n})")),
                result => {
                    result?;
                    break;
                }
            }
        }
        Ok(path)
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        // Whatever stays is found by `remove_interrupted`.
        let _ = fs::remove_dir_all(&self.folder);
        drop(self.lock.take());
        let _ = fs::remove_file(&self.lock_path);
    }
}

impl Folders {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the backups of the save's title are, in the folder of its console.
    fn places(&self, save: &Save) -> (PathBuf, PathBuf) {
        let console = save.console.0[..8].iter().fold(String::new(), |mut name, b| {
            let _ = write!(name, "{b:02x}");
            name
        });
        let console = self.root.join(console);
        let title = console.join(format!("{:016x}", save.title));
        (console, title)
    }

    /// The folder for the backups of the save's title.
    fn for_save(&self, save: &Save) -> io::Result<PathBuf> {
        let (console, title) = self.places(save);
        ensure_folder(&console)?;
        ensure_folder(&title)?;
        Ok(title)
    }

    /// All backups of one save whose description is intact. There are none of a
    /// save in an unknown system, as those could be from another one.
    pub fn of_save(&self, save: &Save) -> io::Result<Vec<(PathBuf, Manifest)>> {
        let mut found = Vec::new();
        let (console, title) = self.places(save);
        // What is behind a link was not put there by this program.
        for place in [&console, &title] {
            match fs::symlink_metadata(place) {
                Ok(about) if about.is_dir() => {}
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => return Ok(found),
            }
        }
        for folder in folders_in(&title)? {
            let Ok(manifest) = read_manifest(&folder) else { continue };
            if manifest.save == *save && save.environment.is_same(manifest.save.environment) {
                found.push((folder, manifest));
            }
        }
        Ok(found)
    }

    /// The newest backup of a save that `is_wanted` accepts and that is
    /// [as it was made](check). Damaged ones are passed over.
    pub fn find_sound(
        &self,
        save: &Save,
        is_wanted: impl Fn(&Path, &Manifest) -> bool,
    ) -> io::Result<Option<PathBuf>> {
        let mut found = self.of_save(save)?;
        found.retain(|(folder, manifest)| is_wanted(folder, manifest));
        found.sort_by(|(a, x), (b, y)| (y.created, b).cmp(&(x.created, a)));
        let is_sound = |(folder, manifest): &(PathBuf, Manifest)| check(folder).is_ok_and(|m| m == *manifest);
        Ok(found.into_iter().find(is_sound).map(|(folder, _)| folder))
    }

    /// Deletes a backup. If that is interrupted, it is gone from the list, and
    /// [`Self::remove_interrupted`] finds the rest.
    pub fn delete(&self, backup: &Path) -> io::Result<()> {
        let bin = self.begin()?;
        move_new(backup, &bin.folder.join("deleted"))
    }

    /// Deletes the oldest automatic backups of a save, so that at most `keep` are
    /// left, and returns how many it deleted. `newest` always stays, whatever the clock
    /// said when the others were made, and unless all of it can still be read as it
    /// was made, nothing is deleted. Those
    /// that the user asked for, those that do not tell, and those with a damaged
    /// description stay too.
    ///
    /// Nothing is deleted of a system on the SD card. A copy of it, or another one
    /// that was started from the same place, looks the same, so what seems to be
    /// old could be the newest of its kind.
    ///
    /// One that cannot be deleted stays whole and does not keep the others from
    /// being deleted. Then the first error is returned.
    pub fn thin(&self, save: &Save, keep: usize, newest: &Path) -> io::Result<usize> {
        let mut old = self.of_save(save)?;
        if !old.iter().any(|(folder, _)| folder == newest) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "the new backup is not there"));
        }
        if save.environment != Environment::SysMmc {
            return Ok(0);
        }
        if let Err(damage) = check(newest) {
            let why = format!("the new backup is damaged: {damage:?}");
            return Err(io::Error::new(io::ErrorKind::InvalidData, why));
        }
        old.retain(|(folder, manifest)| manifest.is_automatic && folder != newest);
        old.sort_by(|(a, x), (b, y)| (y.created, b).cmp(&(x.created, a)));
        let surplus = old.split_off(old.len().min(keep.saturating_sub(1)));
        let (mut count, mut result) = (0, Ok(()));
        for (folder, _) in &surplus {
            match self.delete(folder) {
                Ok(()) => count += 1,
                // Somebody else did it.
                Err(_)
                    if fs::symlink_metadata(folder).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
                Err(e) => result = result.and(Err(e)),
            }
        }
        result.map(|()| count)
    }

    pub(crate) fn begin(&self) -> io::Result<Incoming> {
        fs::create_dir_all(&self.root)?;
        let parent = self.root.join(INCOMPLETE);
        ensure_folder(&parent)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        for n in 0.. {
            let name = format!("{now:x}-{:x}-{n}", std::process::id());
            let lock_path = parent.join(format!("{name}.lock"));
            // Nobody else can open or delete it as long as it is open here.
            let lock = OpenOptions::new().write(true).create_new(true).share_mode(0).open(&lock_path);
            let lock = match lock {
                Err(_) if n < 100 && fs::symlink_metadata(&lock_path).is_ok() => continue,
                lock => lock?,
            };
            let incoming = Incoming { folder: parent.join(name), lock_path, lock: Some(lock) };
            fs::create_dir(&incoming.folder)?;
            return Ok(incoming);
        }
        unreachable!("the loop ends with an error")
    }

    /// All backups, the newest of each title first.
    pub fn list(&self) -> io::Result<Vec<Backup>> {
        let mut backups = Vec::new();
        for console in folders_in(&self.root)? {
            if console.file_name().is_some_and(|name| name == INCOMPLETE) {
                continue;
            }
            for title in folders_in(&console)? {
                for folder in folders_in(&title)?.into_iter().rev() {
                    let content = read_manifest(&folder);
                    backups.push(Backup { folder, content });
                }
            }
        }
        Ok(backups)
    }

    /// Number of backups that were not finished, or are being received.
    pub fn unfinished(&self) -> io::Result<usize> {
        Ok(folders_in(&self.root.join(INCOMPLETE))?.len())
    }

    /// Deletes what is left of backups that were interrupted, for example by a
    /// power failure, and returns their number. Those being received stay.
    pub fn remove_interrupted(&self) -> io::Result<usize> {
        let parent = self.root.join(INCOMPLETE);
        let mut count = 0;
        if !fs::symlink_metadata(&parent).is_ok_and(|m| m.is_dir()) {
            return Ok(count);
        }
        for folder in folders_in(&parent)? {
            let mut lock = folder.clone().into_os_string();
            lock.push(".lock");
            match fs::remove_file(lock) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => continue,
                _ => {}
            }
            match fs::remove_dir_all(&folder) {
                // It was finished or given up a moment ago.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                result => result.map(|()| count += 1)?,
            }
        }
        Ok(count)
    }
}
