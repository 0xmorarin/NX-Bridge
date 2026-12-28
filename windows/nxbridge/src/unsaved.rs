//! Changes that programs made through the drive, but that the console did not
//! store, or did not confirm. Their content stays on this computer until the user
//! deletes it.
//!
//! Each console has a folder with the files, and in it one with a note about each.
//! A note is there before its file gets any content, so that whatever ends the
//! program, it is known what the file is. What has no usable note is shown, but
//! never deleted. None of this is in the folder with the settings, as those can be
//! deleted with the program.
//!
//! Links in place of any of it are refused. Folders are held open while something
//! in them is read or deleted, so that nobody can exchange them meanwhile.

use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use nxbridge_core::tls::Fingerprint;
use nxbridge_drive::{Content, Failure, Task, Why, Writing};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, SetFileInformationByHandle,
};

use crate::status_file::fingerprint_of;
use crate::{Texts, files};

const NOTES: &str = "notes";
/// Says in a note that a program is still writing the file.
const OPEN: &str = "open";
/// Longer than any note.
const MAX_NOTE: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Failed(Why),
    /// The program with the drive was ended while the file was in use. It may or
    /// may not have been stored.
    Interrupted,
    /// There is no note that tells what this is, or it cannot be read.
    Unclear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsaved {
    pub console: Option<Fingerprint>,
    /// On the console, or only a name on this computer if that is not known.
    pub path: String,
    pub what: Task,
    /// Whether there is content on this computer.
    pub has_content: bool,
    pub reason: Reason,
    note: Option<PathBuf>,
}

impl Unsaved {
    /// The folder on this computer with the content, if there is any.
    pub fn folder(&self) -> Option<&Path> {
        match &self.what {
            Task::Store { file, .. } if self.has_content => file.parent(),
            _ => None,
        }
    }

    /// Nobody can say what an unclear one is, so the user has to look at it.
    pub fn can_be_deleted(&self) -> bool {
        self.reason != Reason::Unclear
    }
}

/// What the user is told about it, apart from its path.
pub fn describe_unsaved(texts: &Texts, unsaved: &Unsaved) -> Vec<String> {
    let mut all = Vec::new();
    match &unsaved.what {
        Task::Store { .. } => {}
        Task::Delete => all.push(texts.get("unsaved_delete").into()),
        Task::Move { to } => all.push(texts.with("unsaved_move", to)),
    }
    all.push(match &unsaved.reason {
        Reason::Interrupted => texts.get("why_interrupted").into(),
        Reason::Unclear => texts.get("why_unclear").into(),
        Reason::Failed(Why::Conflict) => texts.get("why_conflict").into(),
        Reason::Failed(Why::NoSpace) => texts.get("why_space").into(),
        Reason::Failed(Why::Disconnected) => texts.get("why_disconnected").into(),
        Reason::Failed(Why::Unknown) => texts.get("why_unknown").into(),
        Reason::Failed(Why::Incomplete) => texts.get("why_incomplete").into(),
        Reason::Failed(Why::Other(why)) => texts.with("problem", why),
    });
    if let Task::Store { content, .. } = unsaved.what {
        let key = match content {
            _ if !unsaved.has_content => Some("unsaved_missing"),
            Content::Whole => None,
            Content::Part if unsaved.reason == Reason::Failed(Why::Incomplete) => None,
            Content::Part => Some("why_incomplete"),
            Content::Unsure => Some("unsaved_unsure"),
        };
        all.extend(key.map(|key| texts.get(key).into()));
    }
    all
}

fn words(reason: &Reason) -> String {
    match reason {
        Reason::Interrupted | Reason::Unclear => OPEN.into(),
        Reason::Failed(Why::Conflict) => "conflict".into(),
        Reason::Failed(Why::NoSpace) => "no-space".into(),
        Reason::Failed(Why::Disconnected) => "disconnected".into(),
        Reason::Failed(Why::Unknown) => "unknown".into(),
        Reason::Failed(Why::Incomplete) => "incomplete".into(),
        Reason::Failed(Why::Other(why)) => format!("other {}", one_line(why)),
    }
}

fn reason_of(words: &str) -> Option<Reason> {
    Some(Reason::Failed(match words {
        // Earlier versions wrote the other one.
        OPEN | "interrupted" => return Some(Reason::Interrupted),
        "conflict" => Why::Conflict,
        "no-space" => Why::NoSpace,
        "disconnected" => Why::Disconnected,
        "unknown" => Why::Unknown,
        "incomplete" => Why::Incomplete,
        other => Why::Other(other.strip_prefix("other ")?.into()),
    }))
}

fn task_words(what: &Task) -> String {
    match what {
        Task::Store { content: Content::Whole, .. } => "store whole".into(),
        Task::Store { content: Content::Part, .. } => "store part".into(),
        Task::Store { content: Content::Unsure, .. } => "store unsure".into(),
        Task::Delete => "delete".into(),
        Task::Move { to } => format!("move {}", one_line(to)),
    }
}

fn task_of(words: &str, file: PathBuf) -> Option<Task> {
    let content = match words {
        "store whole" => Content::Whole,
        "store part" => Content::Part,
        "store unsure" => Content::Unsure,
        "delete" => return Some(Task::Delete),
        other => return Some(Task::Move { to: other.strip_prefix("move ")?.into() }),
    };
    Some(Task::Store { file, content })
}

fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

fn note_text(console: Fingerprint, path: &str, what: &Task, reason: &Reason) -> String {
    format!("{console:?}\n{}\n{}\n{}\n", words(reason), one_line(path), task_words(what))
}

fn with_path(path: &Path) -> impl FnOnce(io::Error) -> io::Error + '_ {
    move |e| io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

fn refuse_link(file: &File, is_folder: bool) -> io::Result<()> {
    let attributes = file.metadata()?.file_attributes();
    let is_as_expected = attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) == is_folder;
    let error = || io::Error::new(io::ErrorKind::InvalidInput, "something else is in this place");
    if is_as_expected { Ok(()) } else { Err(error()) }
}

/// While the result exists, the folder cannot be moved, deleted or exchanged.
fn hold(folder: &Path) -> io::Result<File> {
    let open = || {
        let held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(folder)?;
        refuse_link(&held, true).map(|()| held)
    };
    open().map_err(with_path(folder))
}

/// `None` if it does not exist.
fn if_there<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn names_in(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let names = || -> io::Result<_> { fs::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect() };
    names().map_err(with_path(folder))
}

#[derive(PartialEq, Eq)]
enum State {
    Gone,
    /// A program is still writing it.
    InUse,
    Free,
}

fn state_of(file: &Path) -> State {
    // A drive does not let others share writing, and so this fails.
    let probe = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(file);
    match probe {
        Err(e) if e.kind() == io::ErrorKind::NotFound => State::Gone,
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => State::InUse,
        _ => State::Free,
    }
}

/// Deletes a file for good, unless it is in use or something else.
fn delete_file(path: &Path) -> io::Result<()> {
    let delete = || {
        let file = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        refuse_link(&file, false)?;
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the pointer and size describe `info`.
        let is_done = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        };
        if is_done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    };
    if_there(delete()).map(drop).map_err(with_path(path))
}

/// A folder of a console, which has the console's fingerprint as its name. Earlier
/// versions used only its start.
struct Folder {
    path: PathBuf,
    name: String,
}

impl Folder {
    fn of(path: PathBuf) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_owned();
        let is_one = matches!(name.len(), 16 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit());
        is_one.then_some(Self { path, name })
    }

    /// `None` if the note does not make sense, or is about another console.
    fn read_note(&self, note: &Path) -> Option<Unsaved> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(note)
            .ok()?;
        refuse_link(&file, false).ok()?;
        let mut text = String::new();
        file.take(MAX_NOTE).read_to_string(&mut text).ok()?;
        // Otherwise the end is missing.
        let lines: Vec<_> = text.strip_suffix('\n')?.split('\n').collect();
        let content = self.path.join(note.file_name()?);
        let has_content = state_of(&content) != State::Gone;
        let (console, reason, path, what) = match lines[..] {
            [console, reason, path, what] => (console, reason, path, task_of(what, content)?),
            [console, reason, path] if self.name.len() == 16 => {
                let store = Task::Store { file: content, content: Content::Unsure };
                (console, reason, path, if has_content { store } else { Task::Delete })
            }
            _ => return None,
        };
        if path.is_empty() || !console.starts_with(&self.name) {
            return None;
        }
        let (console, reason) = (Some(fingerprint_of(console)?), reason_of(reason)?);
        Some(Unsaved { console, path: path.into(), what, has_content, reason, note: Some(note.into()) })
    }

    fn unclear(&self, file: &Path, note: Option<&Path>) -> Unsaved {
        Unsaved {
            console: fingerprint_of(&self.name),
            path: file.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            what: Task::Store { file: file.into(), content: Content::Unsure },
            has_content: state_of(file) != State::Gone,
            reason: Reason::Unclear,
            note: note.map(Into::into),
        }
    }

    /// Leaves out what a program is still writing.
    fn list(&self, all: &mut Vec<Unsaved>) -> io::Result<()> {
        let _held = hold(&self.path)?;
        let notes = self.path.join(NOTES);
        let held_notes = if_there(hold(&notes));
        // Without them, the files are listed nevertheless.
        let listed = match &held_notes {
            Ok(Some(_)) => names_in(&notes),
            _ => Ok(Vec::new()),
        };
        let (listed, problem) = match (listed, held_notes) {
            (Ok(listed), Ok(_)) => (listed, Ok(())),
            (Err(e), _) | (_, Err(e)) => (Vec::new(), Err(e)),
        };
        for note in listed {
            let file = self.path.join(note.file_name().unwrap_or_default());
            let one = self.read_note(&note).unwrap_or_else(|| self.unclear(&file, Some(&note)));
            // A drive removes the note, and then the file.
            let is_at_work = matches!(one.reason, Reason::Interrupted | Reason::Unclear)
                && (state_of(&file) == State::InUse || state_of(&note) == State::Gone);
            if !is_at_work {
                all.push(one);
            }
        }
        for file in names_in(&self.path)? {
            let note = notes.join(file.file_name().unwrap_or_default());
            let has_note = problem.is_ok() && state_of(&note) != State::Gone;
            if file != notes && !has_note && state_of(&file) == State::Free {
                all.push(self.unclear(&file, None));
            }
        }
        problem
    }
}

/// The folder for all consoles.
#[derive(Clone)]
pub struct UnsavedFiles(PathBuf);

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

    /// For the drive of a console.
    pub(crate) fn of_drive(
        &self,
        console: Fingerprint,
        told: impl Fn(&Unsaved) + Send + Sync + 'static,
    ) -> io::Result<Writing> {
        let folder = self.0.join(format!("{console:?}"));
        let notes = folder.join(NOTES);
        fs::create_dir_all(&notes)?;
        // For as long as there is the drive.
        let held = [hold(&self.0)?, hold(&folder)?, hold(&notes)?];

        let to = notes.clone();
        let note = move |file: &Path, path: Option<&str>| {
            let _held = &held;
            let note = to.join(file.file_name().unwrap_or_default());
            let Some(path) = path else { return if_there(fs::remove_file(note)).map(drop) };
            let what = Task::Store { file: file.into(), content: Content::Unsure };
            // Waiting until it is safe would make small files slow. Should it get
            // lost with the power, the file is shown as unclear.
            fs::write(note, note_text(console, path, &what, &Reason::Interrupted))
        };
        let report = move |Failure { path, what, why }: Failure| {
            let (name, has_content) = match &what {
                Task::Store { file, .. } => (file.file_name().unwrap_or_default().to_owned(), true),
                _ => {
                    let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                    let random = RandomState::new().build_hasher().finish();
                    (format!("{:016x}-{random:016x}", time.as_nanos() as u64).into(), false)
                }
            };
            let (note, reason) = (notes.join(name), Reason::Failed(why));
            // If that fails, the earlier note still tells what the file is.
            let _ = files::write(&note, note_text(console, &path, &what, &reason).as_bytes());
            told(&Unsaved { console: Some(console), path, what, has_content, reason, note: Some(note) });
        };
        Ok(Writing { folder, note: Box::new(note), report: Box::new(report) })
    }

    /// The newest first, and the last problem if not all of it could be read.
    pub fn list(&self) -> (Vec<Unsaved>, io::Result<()>) {
        let mut all = Vec::new();
        let result = self.list_to(&mut all);
        // Their names start with the time.
        let name = |one: &Unsaved| {
            let note = one.note.as_deref().and_then(Path::file_name);
            note.map_or_else(|| one.path.clone(), |name| name.to_string_lossy().into_owned())
        };
        all.sort_by_key(|one| std::cmp::Reverse(name(one)));
        (all, result)
    }

    fn list_to(&self, all: &mut Vec<Unsaved>) -> io::Result<()> {
        let Some(_held) = if_there(hold(&self.0))? else { return Ok(()) };
        let mut result = Ok(());
        for folder in names_in(&self.0)?.into_iter().filter_map(Folder::of) {
            if let Err(e) = folder.list(all) {
                result = Err(e);
            }
        }
        result
    }

    /// Deletes the content on this computer for good, and then its note.
    pub fn delete(&self, unsaved: &Unsaved) -> io::Result<()> {
        let refused = |why| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        let Some(note) = unsaved.note.as_ref().filter(|_| unsaved.can_be_deleted()) else {
            return refused("nobody knows what this is");
        };
        let (Some(notes), Some(name)) = (note.parent(), note.file_name()) else {
            return refused("this is no note");
        };
        let folder = notes.parent().filter(|f| f.parent() == Some(&self.0));
        let Some(folder) = folder.filter(|_| notes.ends_with(NOTES)) else {
            return refused("this is not in the folder");
        };
        let _held = [hold(&self.0)?, hold(folder)?, hold(notes)?];
        if let Task::Store { .. } = unsaved.what {
            delete_file(&folder.join(name))?;
        }
        delete_file(note)
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;

    use super::*;

    const CONSOLE: Fingerprint = Fingerprint([0xa5; 32]);

    fn setup() -> (TempDir, UnsavedFiles, Writing) {
        let dir = tempfile::tempdir().unwrap();
        let all = UnsavedFiles::open_in(dir.path().join("unsaved"));
        let writing = all.of_drive(CONSOLE, |_| ()).unwrap();
        (dir, all, writing)
    }

    /// All of it, without problems.
    fn list(all: &UnsavedFiles) -> Vec<Unsaved> {
        let (list, result) = all.list();
        result.unwrap();
        list
    }

    /// As a drive has it while a program writes.
    fn in_use(file: &Path) -> File {
        let share = FILE_SHARE_READ | FILE_SHARE_DELETE;
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(share)
            .open(file)
            .unwrap()
    }

    fn store(file: &Path, content: Content) -> Task {
        Task::Store { file: file.into(), content }
    }

    fn junction(at: &Path, to: &Path) {
        let out = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }

    #[test]
    fn unsaved_changes_are_listed_until_they_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let all = UnsavedFiles::open_in(dir.path().join("unsaved"));
        assert_eq!(list(&all), []);
        let told = Arc::new(Mutex::new(Vec::new()));
        let to = told.clone();
        let writing = all.of_drive(CONSOLE, move |u| to.lock().unwrap().push(u.clone())).unwrap();
        let reasons = [
            (Why::Conflict, Content::Whole),
            (Why::NoSpace, Content::Unsure),
            (Why::Disconnected, Content::Whole),
            (Why::Unknown, Content::Whole),
            (Why::Incomplete, Content::Part),
            (Why::Other("a b".into()), Content::Whole),
        ];
        for (i, (why, content)) in reasons.into_iter().enumerate() {
            let file = writing.folder.join(format!("{i} ゲーム.txt"));
            fs::write(&file, b"x").unwrap();
            let path = format!("/a/{i} ゲーム.txt");
            (writing.note)(&file, Some(&path)).unwrap();
            (writing.report)(Failure { path, what: store(&file, content), why });
        }
        (writing.report)(Failure { path: "/b".into(), what: Task::Delete, why: Why::Disconnected });
        let what = Task::Move { to: "/c d".into() };
        (writing.report)(Failure { path: "/b".into(), what, why: Why::Unknown });

        let listed = list(&all);
        assert_eq!(listed.len(), 8);
        assert_eq!(listed.iter().filter(|u| !u.has_content).count(), 2);
        for told in told.lock().unwrap().iter() {
            assert!(listed.contains(told), "{told:?}");
        }
        for unsaved in &listed {
            all.delete(unsaved).unwrap();
        }
        assert_eq!(list(&all), []);
        assert_eq!(names_in(&writing.folder).unwrap(), [writing.folder.join(NOTES)]);
    }

    #[test]
    fn what_was_in_use_is_found_after_a_crash() {
        let (_dir, all, writing) = setup();
        let file = writing.folder.join("1f my file.txt");
        let used = in_use(&file);
        // There is no moment in which something is shown that a drive is at work with.
        assert_eq!(list(&all), []);
        (writing.note)(&file, Some("/a/my file.txt")).unwrap();
        (writing.note)(&file, Some("/b/my file.txt")).unwrap();
        assert_eq!(list(&all), []);
        drop(used);
        // Nobody has to start a drive for it.
        let listed = list(&all);
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!((&*listed[0].path, &listed[0].reason), ("/b/my file.txt", &Reason::Interrupted));
        assert_eq!((listed[0].console, &listed[0].what), (Some(CONSOLE), &store(&file, Content::Unsure)));
        // Not while something uses it again.
        let used = in_use(&file);
        assert!(all.delete(&listed[0]).is_err());
        drop(used);
        assert!(file.exists());
        all.delete(&listed[0]).unwrap();
        assert!(!file.exists() && list(&all).is_empty());

        // Someone deleted the content.
        (writing.note)(&file, Some("/a")).unwrap();
        assert!(!list(&all)[0].has_content);
        (writing.note)(&file, None).unwrap();
        assert_eq!(list(&all), []);
    }

    #[test]
    fn what_has_no_usable_note_is_shown_but_never_deleted() {
        let (_dir, all, writing) = setup();
        let notes = writing.folder.join(NOTES);
        let good = note_text(CONSOLE, "/f", &store(Path::new("f"), Content::Whole), &Reason::Interrupted);
        let other = Fingerprint([0xa6; 32]);
        let bad = [
            String::new(),
            good[..good.len() - 1].into(),
            good[..70].into(),
            good.replace("open", "what"),
            good.replace("store", "what"),
            good.replace("/f", ""),
            good.replace(&format!("{CONSOLE:?}"), &format!("{other:?}")),
            "\0".repeat(100),
        ];
        for (i, text) in bad.iter().enumerate() {
            fs::write(writing.folder.join(format!("{i}")), b"x").unwrap();
            fs::write(notes.join(format!("{i}")), text).unwrap();
        }
        fs::write(writing.folder.join("holiday.jpg"), b"mine").unwrap();
        fs::create_dir(writing.folder.join("folder")).unwrap();
        let listed = list(&all);
        assert_eq!(listed.len(), bad.len() + 2);
        for one in &listed {
            assert_eq!(one.reason, Reason::Unclear, "{one:?}");
            assert_eq!(one.folder(), Some(&*writing.folder));
            assert!(all.delete(one).is_err());
        }
        assert_eq!(list(&all), listed);

        // A drive is still at work with it.
        let used = in_use(&writing.folder.join("0"));
        assert_eq!(list(&all).len(), listed.len() - 1);
        drop(used);
    }

    #[test]
    fn folders_of_earlier_versions_are_read() {
        let (_dir, all, _writing) = setup();
        let folder = all.0.join("a5".repeat(8));
        fs::create_dir_all(folder.join(NOTES)).unwrap();
        fs::write(folder.join("1 f"), b"x").unwrap();
        fs::write(folder.join("notes/1 f"), format!("{CONSOLE:?}\nconflict\n/f\n")).unwrap();
        fs::write(folder.join("notes/2 not deleted"), format!("{CONSOLE:?}\nno-space\n/g\n")).unwrap();
        fs::write(folder.join("3 h"), b"x").unwrap();
        let listed = list(&all);
        assert_eq!(listed.iter().map(|u| &*u.path).collect::<Vec<_>>(), ["3 h", "/g", "/f"]);
        assert_eq!((listed[0].console, &listed[0].reason), (None, &Reason::Unclear));
        assert_eq!((&listed[1].what, listed[1].console), (&Task::Delete, Some(CONSOLE)));
        assert_eq!(listed[2].what, store(&folder.join("1 f"), Content::Unsure));
        all.delete(&listed[2]).unwrap();
        assert_eq!(list(&all).len(), 2);
    }

    #[test]
    fn consoles_whose_names_start_alike_have_their_own_folders() {
        let (_dir, all, writing) = setup();
        let mut alike = CONSOLE;
        alike.0[31] = 0;
        assert_ne!(all.of_drive(alike, |_| ()).unwrap().folder, writing.folder);
    }

    #[test]
    fn links_are_refused_and_what_they_lead_to_stays() {
        let (dir, all, writing) = setup();
        let mine = dir.path().join("mine");
        fs::create_dir_all(mine.join(NOTES)).unwrap();
        fs::write(mine.join("f"), b"mine").unwrap();
        let text = note_text(CONSOLE, "/f", &store(Path::new("f"), Content::Whole), &Reason::Interrupted);
        fs::write(mine.join("notes/f"), &text).unwrap();
        let folder = writing.folder.clone();
        // A link instead of a file.
        junction(&folder.join("link"), &mine);
        fs::write(folder.join("notes/link"), &text).unwrap();
        let listed = list(&all);
        assert_eq!(listed.len(), 1);
        assert!(all.delete(&listed[0]).is_err());

        fs::write(folder.join("f"), b"x").unwrap();
        fs::write(folder.join("notes/f"), &text).unwrap();
        let one = list(&all)
            .into_iter()
            .find(|u| u.has_content && u.path == "/f" && u.note.as_ref().unwrap().ends_with("f"));
        let one = one.unwrap();
        // While there is a drive, nobody can exchange its folders.
        let aside = dir.path().join("aside");
        for held in [&folder, &folder.join(NOTES), &all.0] {
            assert!(fs::rename(held, &aside).is_err());
        }
        drop(writing);
        // A link instead of the notes, the folder and all of it.
        for place in [&folder.join(NOTES), &folder, &all.0] {
            fs::rename(place, &aside).unwrap();
            junction(place, &mine);
            let (listed, result) = all.list();
            assert!(result.is_err() && listed.iter().all(|u| !u.can_be_deleted()), "{listed:?}");
            assert!(all.delete(&one).is_err());
            assert!(all.of_drive(CONSOLE, |_| ()).is_err());
            fs::remove_dir(place).unwrap();
            fs::rename(&aside, place).unwrap();
        }
        assert_eq!(fs::read(mine.join("f")).unwrap(), b"mine");
        assert!(mine.join("notes/f").exists());
        all.delete(&one).unwrap();
        assert!(!folder.join("f").exists());
    }

    #[test]
    fn a_folder_that_cannot_be_read_does_not_hide_the_others() {
        let (_dir, all, writing) = setup();
        let file = writing.folder.join("f");
        fs::write(&file, b"x").unwrap();
        (writing.note)(&file, Some("/f")).unwrap();
        // A file is in the place of a folder.
        for name in ["0".repeat(64), "f".repeat(64)] {
            fs::write(all.0.join(name), b"x").unwrap();
        }
        let (listed, result) = all.list();
        assert_eq!((listed.len(), result.is_err()), (1, true));
    }
}
