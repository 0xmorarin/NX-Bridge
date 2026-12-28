//! Changes that programs made through the drive, but that the console did not
//! store. Their content stays on this computer until the user deletes it.
//!
//! Each console has a folder with the files, and next to them one with a note
//! about each. They are not in the folder with the settings, as those can be
//! deleted with the program.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nxbridge_core::tls::Fingerprint;
use nxbridge_drive::{Failure, Why, Writing};

use crate::files;
use crate::status_file::fingerprint_of;

const NOTES: &str = "notes";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Failed(Why),
    /// The program with the drive was ended before the file was stored.
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsaved {
    pub console: Fingerprint,
    /// On the console. Only its last part if the rest is not known any more.
    pub path: String,
    /// The content, or `None` if it was about deleting something.
    pub file: Option<PathBuf>,
    pub reason: Reason,
    note: PathBuf,
}

/// The folder for all consoles.
#[derive(Clone)]
pub struct UnsavedFiles(PathBuf);

fn words(reason: &Reason) -> String {
    match reason {
        Reason::Interrupted => "interrupted".into(),
        Reason::Failed(Why::Conflict) => "conflict".into(),
        Reason::Failed(Why::NoSpace) => "no-space".into(),
        Reason::Failed(Why::Disconnected) => "disconnected".into(),
        Reason::Failed(Why::Other(why)) => format!("other {}", why.replace(['\r', '\n'], " ")),
    }
}

fn reason_of(words: &str) -> Reason {
    match words {
        "interrupted" => Reason::Interrupted,
        "conflict" => Reason::Failed(Why::Conflict),
        "no-space" => Reason::Failed(Why::NoSpace),
        "disconnected" => Reason::Failed(Why::Disconnected),
        other => Reason::Failed(Why::Other(other.strip_prefix("other ").unwrap_or(other).into())),
    }
}

/// Files, without folders, in a folder that need not exist.
fn files_in(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(folder) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            files.push(entry.path());
        }
    }
    Ok(files)
}

fn write_note(note: &Path, console: Fingerprint, path: &str, reason: &Reason) -> io::Result<()> {
    files::write(note, format!("{console:?}\n{}\n{path}\n", words(reason)).as_bytes())
}

fn read_note(note: PathBuf) -> Option<Unsaved> {
    let text = String::from_utf8(fs::read(&note).ok()?).ok()?;
    let mut lines = text.lines();
    let console = fingerprint_of(lines.next()?)?;
    let (reason, path) = (reason_of(lines.next()?), lines.next()?.into());
    let file = note.parent()?.parent()?.join(note.file_name()?);
    Some(Unsaved { console, path, file: file.is_file().then_some(file), reason, note })
}

impl UnsavedFiles {
    /// Next to the user's documents, like backups.
    pub fn open() -> io::Result<Self> {
        let home = std::env::var_os("USERPROFILE")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "USERPROFILE is not set"))?;
        Ok(Self(PathBuf::from(home).join("NX Bridge Unsaved")))
    }

    pub fn open_in(folder: PathBuf) -> Self {
        Self(folder)
    }

    /// For the drive of a console. Finds what an earlier one left when its
    /// program was ended.
    pub(crate) fn of_drive(
        &self,
        console: Fingerprint,
        told: impl Fn(&Unsaved) + Send + Sync + 'static,
    ) -> io::Result<Writing> {
        let folder = self.0.join(format!("{:.16}", format!("{console:?}")));
        let notes = folder.join(NOTES);
        fs::create_dir_all(&notes)?;
        for file in files_in(&folder)? {
            let Some(name) = file.file_name() else { continue };
            // Another program may still be at work with it.
            let is_used = OpenOptions::new().read(true).share_mode(0).open(&file).is_err();
            if is_used || notes.join(name).exists() {
                continue;
            }
            let name_on_console = name.to_string_lossy();
            let path = name_on_console.split_once(' ').map_or(&*name_on_console, |(_, name)| name);
            write_note(&notes.join(name), console, path, &Reason::Interrupted)?;
        }
        let report = move |failure: Failure| {
            let name = failure.kept.as_ref().and_then(|f| Some(f.file_name()?.to_owned()));
            let name = name.unwrap_or_else(|| {
                let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                format!("{:x} not deleted", time.as_nanos()).into()
            });
            let (note, reason) = (notes.join(name), Reason::Failed(failure.why));
            // Without a note, the file is found when the next drive starts.
            let _ = write_note(&note, console, &failure.path, &reason);
            told(&Unsaved { console, path: failure.path, file: failure.kept, reason, note });
        };
        Ok(Writing { folder, report: Box::new(report) })
    }

    /// The newest first.
    pub fn list(&self) -> io::Result<Vec<Unsaved>> {
        let entries = match fs::read_dir(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries?,
        };
        let mut notes = Vec::new();
        for entry in entries {
            notes.extend(files_in(&entry?.path().join(NOTES))?);
        }
        // Their names start with the time.
        notes.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        Ok(notes.into_iter().filter_map(read_note).collect())
    }

    /// Deletes the content on this computer for good.
    pub fn delete(&self, unsaved: &Unsaved) -> io::Result<()> {
        for path in unsaved.file.iter().chain([&unsaved.note]) {
            assert!(path.starts_with(&self.0), "only what is in the folder is deleted");
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    const CONSOLE: Fingerprint = Fingerprint([0xa5; 32]);

    #[test]
    fn unsaved_files_are_listed_until_they_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let all = UnsavedFiles::open_in(dir.path().join("unsaved"));
        assert_eq!(all.list().unwrap(), []);
        let told = Arc::new(Mutex::new(Vec::new()));
        let to = told.clone();
        let writing = all.of_drive(CONSOLE, move |u| to.lock().unwrap().push(u.clone())).unwrap();
        let reasons = [Why::Conflict, Why::NoSpace, Why::Disconnected, Why::Other("a\nb".into())];
        for (i, why) in reasons.into_iter().enumerate() {
            let kept = writing.folder.join(format!("{i} ゲーム.txt"));
            fs::write(&kept, b"x").unwrap();
            (writing.report)(Failure { path: format!("/a/{i} ゲーム.txt"), kept: Some(kept), why });
        }
        (writing.report)(Failure { path: "/b".into(), kept: None, why: Why::Disconnected });

        let list = all.list().unwrap();
        assert_eq!(list.len(), 5);
        assert_eq!(list.iter().filter(|u| u.file.is_none()).count(), 1);
        for told in told.lock().unwrap().iter().filter(|u| u.path != "/a/3 ゲーム.txt") {
            assert!(list.contains(told), "{told:?}");
        }
        for unsaved in &list {
            all.delete(unsaved).unwrap();
        }
        assert_eq!(all.list().unwrap(), []);
        assert!(files_in(&writing.folder).unwrap().is_empty());
    }

    #[test]
    fn unsaved_files_are_found_after_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let all = UnsavedFiles::open_in(dir.path().into());
        let folder = all.of_drive(CONSOLE, |_| ()).unwrap().folder;
        fs::write(folder.join("1f my file.txt"), b"x").unwrap();
        let used = fs::File::create(folder.join("20 used.txt")).unwrap();
        for _ in 0..2 {
            all.of_drive(CONSOLE, |_| ()).unwrap();
            let list = all.list().unwrap();
            assert_eq!(list.len(), 1, "{list:?}");
            assert_eq!((&*list[0].path, &list[0].reason), ("my file.txt", &Reason::Interrupted));
            assert_eq!(fs::read(list[0].file.as_ref().unwrap()).unwrap(), b"x");
        }
        drop(used);
        all.of_drive(CONSOLE, |_| ()).unwrap();
        assert_eq!(all.list().unwrap().len(), 2);
    }
}
