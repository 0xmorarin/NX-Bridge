//! Changing files on the console through the drive.
//!
//! What a program writes is collected in a file on this computer, and is sent
//! meanwhile if the program announced how long the file is going to be, as
//! copying does. Then the last of its writes fails if the console did not store
//! the file. Otherwise it is sent when the program flushes or closes the file,
//! and closing cannot fail. What could not be stored then stays on this computer
//! and is reported.
//!
//! If a program was told that writing a part failed, the file is not stored
//! before that part was written again, or cut off. Flushing fails until then,
//! and after closing, the file stays on this computer as an incomplete one. If
//! only flushing failed, the content is whole, and closing tries once more.
//!
//! If nobody can tell whether the console stored a file, its content is compared
//! before anything else is done with it. If that is not possible either, it is
//! reported as unknown, never as stored.
//!
//! On the console, a file is always replaced as a whole. Attributes and times
//! that programs set are not kept, as on other simple file systems, and reading
//! them tells what the console has.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use nxbridge_core::{
    Entry, Known, Meta, Move, RemoteError, Sending, Store, Subject, UploadError, move_over, once, retrying,
};

use crate::tree::{LookupError, Open, Place, Tree, fold, is_usable};

/// How much is sent at a time while a program still writes.
const PART: usize = 1024 * 1024;

/// Gets a file on this computer, and its path on the console if it is needed.
pub type Note = Box<dyn Fn(&Path, Option<&str>) -> io::Result<()> + Send + Sync>;

pub struct Writing {
    /// An existing folder for what is being written, on this computer.
    pub folder: PathBuf,
    /// Called with a file in the folder and the path on the console before the
    /// file gets any content, and when the path changes. Without a path, the file
    /// is not needed any more, and is about to be deleted.
    pub note: Note,
    /// Called if something could not be done after programs were told that it was,
    /// or if nobody can tell whether it was done.
    pub report: Box<dyn Fn(Failure) + Send + Sync>,
}

#[derive(Debug)]
pub struct Failure {
    /// Path on the console.
    pub path: String,
    pub what: Task,
    pub why: Why,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    /// The content that the console does not have is in this file.
    Store {
        file: PathBuf,
        content: Content,
    },
    Delete,
    Move {
        to: String,
    },
}

/// What is known of content that was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// All that programs wrote.
    Whole,
    /// A part could not be written, which programs were told.
    Part,
    /// It may not have been stored safely on this computer.
    Unsure,
}

/// Each program says it in the user's language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// Something else changed the file on the console, or made one at its path.
    Conflict,
    NoSpace,
    Disconnected,
    /// It may have been done, or not.
    Unknown,
    /// A part of the content is missing.
    Incomplete,
    Other(String),
}

#[derive(Debug)]
pub enum ChangeError {
    /// A folder on the way does not exist.
    NoPath,
    BadName,
    AlreadyExists,
    NotEmpty,
    /// The console, or Windows, does not allow that here.
    Refused,
    /// Programs were told that a part could not be written.
    Incomplete,
    Upload(UploadError),
}

impl From<UploadError> for ChangeError {
    fn from(e: UploadError) -> Self {
        match e {
            UploadError::DestinationExists => Self::AlreadyExists,
            e => Self::Upload(e),
        }
    }
}

impl From<RemoteError> for ChangeError {
    fn from(e: RemoteError) -> Self {
        UploadError::from(e).into()
    }
}

impl From<io::Error> for ChangeError {
    fn from(e: io::Error) -> Self {
        Self::Upload(UploadError::Local(e))
    }
}

impl From<LookupError> for ChangeError {
    fn from(e: LookupError) -> Self {
        match e {
            LookupError::NoName | LookupError::NoPath => Self::NoPath,
            LookupError::Remote(e) => e.into(),
        }
    }
}

type Result<T> = std::result::Result<T, ChangeError>;

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The console may not tell protected places from other reasons.
fn refusal(e: RemoteError) -> ChangeError {
    match e {
        RemoteError::Failed(_) => ChangeError::Refused,
        e => e.into(),
    }
}

/// The same for all spellings of a path that mean the same file.
fn key(path: &str) -> String {
    fold(path).collect()
}

fn is_at_or_below(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Where the content of a draft is.
trait Storage: Send + Sync {
    fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    fn write(&self, data: &[u8], offset: u64) -> io::Result<usize>;
    fn set_len(&self, len: u64) -> io::Result<()>;
    fn sync(&self) -> io::Result<()>;
}

impl Storage for File {
    fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.seek_read(buf, offset)
    }
    fn write(&self, data: &[u8], offset: u64) -> io::Result<usize> {
        self.seek_write(data, offset)
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        File::set_len(self, len)
    }
    fn sync(&self) -> io::Result<()> {
        self.sync_all()
    }
}

type Create = fn(&Path) -> io::Result<Box<dyn Storage>>;

fn create_storage(place: &Path) -> io::Result<Box<dyn Storage>> {
    const SHARE_READ: u32 = 1;
    const SHARE_DELETE: u32 = 4;
    let mut options = OpenOptions::new();
    // Nobody else writes to it. That also shows that it is in use.
    options.read(true).write(true).create_new(true).share_mode(SHARE_READ | SHARE_DELETE);
    Ok(Box::new(options.open(place)?))
}

/// Parts of a file, as the start and end of each. They do not touch.
#[derive(Default)]
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn add(&mut self, mut start: u64, mut end: u64) {
        if start >= end {
            return;
        }
        while let Some((&s, &e)) = self.0.range(..=end).next_back().filter(|(_, e)| **e >= start) {
            self.0.remove(&s);
            (start, end) = (start.min(s), end.max(e));
        }
        self.0.insert(start, end);
    }

    fn remove(&mut self, start: u64, end: u64) {
        while let Some((&s, &e)) = self.0.range(..end).next_back().filter(|(_, e)| **e > start) {
            self.0.remove(&s);
            self.add(s, start);
            self.add(end, e);
            if s < start {
                break;
            }
        }
    }

    /// Up to where there is no gap.
    fn complete_until(&self) -> u64 {
        self.0.get(&0).copied().unwrap_or(0)
    }
}

/// A file that differs from the console's, or did while it was open.
pub struct Draft {
    number: u64,
    /// Has all of the file's content.
    content: Box<dyn Storage>,
    place: PathBuf,
    /// Path on the console, the same for all who have the file open.
    path: Place,
    len: AtomicU64,
    modified: AtomicU64,
    state: Mutex<State>,
}

struct State {
    /// What the console has, or `None` if it has no such file.
    old: Option<Known>,
    is_changed: bool,
    /// The program said how long the file is going to be, and has not written
    /// all of it yet.
    is_announced: bool,
    /// What was written since then.
    written: Ranges,
    /// What programs were told that it was not written.
    failed: Ranges,
    /// Counts the changes.
    changes: u64,
    /// What was sent last, and after how many changes, if nobody could tell whether
    /// the console stored it.
    unsure: Option<(u64, Known)>,
}

impl State {
    fn changed(&mut self) {
        self.is_changed = true;
        self.changes += 1;
    }

    /// The console has it all.
    fn stored(&mut self) {
        (self.is_changed, self.is_announced) = (false, false);
        self.written = Ranges::default();
    }

    /// The version that the console has, as far as is known.
    fn subject(&self, open: &Open) -> Subject {
        Subject::File(self.old.as_ref().map_or(open.meta.version, Known::version))
    }
}

impl Draft {
    pub fn meta(&self) -> Meta {
        let (len, modified) = (self.len.load(Ordering::SeqCst), self.modified.load(Ordering::SeqCst));
        Meta { len, version: 0, modified }
    }

    pub fn read(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            match self.content.read(buf, offset)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => (offset, buf) = (offset + n as u64, &mut buf[n..]),
            }
        }
        Ok(())
    }

    /// Returns how much was written, which is less than all if it failed.
    fn store(&self, offset: u64, data: &[u8]) -> (usize, io::Result<()>) {
        let mut done = 0;
        let mut result = Ok(());
        while done < data.len() {
            match self.content.write(&data[done..], offset + done as u64) {
                // Trying again could go on forever.
                Ok(0) => result = Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => result = Err(e),
            }
            if result.is_err() {
                break;
            }
        }
        if done > 0 {
            self.len.fetch_max(offset + done as u64, Ordering::SeqCst);
        }
        (done, result)
    }
}

/// How many programs have a file or folder open, and its draft if it has one.
struct Slot {
    opens: usize,
    path: Place,
    draft: Option<Arc<Draft>>,
}

pub struct Drafts {
    writing: Writing,
    /// By [`key`]. Never held while waiting for anything else.
    slots: Mutex<HashMap<String, Slot>>,
    /// The console receives one file at a time. Belongs to the draft with the
    /// number. Locked after a draft's state, and before the tree.
    sending: Mutex<Option<(u64, Sending)>>,
    next: AtomicU64,
    /// Locked for writing while something is moved or deleted, and for reading
    /// while a path is looked up and then used. Locked before anything else.
    paths: RwLock<()>,
    create: Create,
}

/// Removes the slot if nobody has the file open, and it is the same one.
fn take_unused(slots: &mut HashMap<String, Slot>, path: &Place) -> Option<Slot> {
    let key = key(&lock(path));
    let is_unused = slots.get(&key).is_some_and(|s| s.opens == 0 && Arc::ptr_eq(&s.path, path));
    if is_unused { slots.remove(&key) } else { None }
}

impl Drafts {
    pub fn new(writing: Writing) -> Self {
        let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
        let (slots, sending) = (Mutex::default(), Mutex::default());
        let (next, paths) = (AtomicU64::new(start), RwLock::default());
        Self { writing, slots, sending, next, paths, create: create_storage }
    }

    pub fn of(&self, path: &str) -> Option<Arc<Draft>> {
        lock(&self.slots).get(&key(path))?.draft.clone()
    }

    /// Adds what the console does not have yet to the listing of a folder.
    pub fn add_to(&self, folder: &str, entries: &mut Vec<Entry>) {
        let drafts: Vec<_> = lock(&self.slots).values().filter_map(|s| s.draft.clone()).collect();
        for draft in drafts {
            let (parent, name) = split(&lock(&draft.path));
            if key(&parent) != key(folder) {
                continue;
            }
            let entry = Entry { is_dir: false, meta: draft.meta(), name };
            match entries.iter_mut().find(|e| fold(&e.name).eq(fold(&entry.name))) {
                Some(old) => old.meta = entry.meta,
                None => entries.push(entry),
            }
        }
    }

    /// To be held while something is looked up and opened.
    pub fn while_paths_stay(&self) -> RwLockReadGuard<'_, ()> {
        self.paths.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Someone opened a file or folder. All who did share its path, so that they
    /// find it after it is moved.
    pub fn opened(&self, path: &str) -> Place {
        let mut slots = lock(&self.slots);
        let new = || Slot { opens: 0, path: Arc::new(Mutex::new(path.into())), draft: None };
        let slot = slots.entry(key(path)).or_insert_with(new);
        slot.opens += 1;
        slot.path.clone()
    }

    fn new_draft(&self, path: Place, old: Option<Known>, meta: Meta) -> io::Result<Arc<Draft>> {
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        let on_console = lock(&path).clone();
        // Starts with the time, and differs from all others, whatever the clock
        // says. The rest tells what it is.
        let random = RandomState::new().build_hasher().finish();
        let name: String = split(&on_console).1.chars().take(60).collect();
        let place = self.writing.folder.join(format!("{number:016x}-{random:016x} {name}"));
        let content = (self.create)(&place)?;
        if let Err(e) = (self.writing.note)(&place, Some(&on_console)) {
            let _ = fs::remove_file(&place);
            return Err(e);
        }
        let state = State {
            old,
            is_changed: false,
            is_announced: false,
            written: Ranges::default(),
            failed: Ranges::default(),
            changes: 0,
            unsure: None,
        };
        Ok(Arc::new(Draft {
            number,
            content,
            place,
            path,
            len: AtomicU64::new(0),
            modified: AtomicU64::new(meta.modified),
            state: Mutex::new(state),
        }))
    }

    /// Deletes what is not needed any more.
    fn discard(&self, draft: &Draft) {
        // Should the rest fail, the file is found without a note.
        let _ = (self.writing.note)(&draft.place, None);
        let _ = fs::remove_file(&draft.place);
    }

    /// Creates a file, and opens it for the first time.
    pub fn create_file<S: Store>(&self, tree: &Mutex<Tree<S>>, name: &str) -> Result<Open> {
        let _paths = self.while_paths_stay();
        let path = self.new_path(tree, name)?;
        // Whether that is allowed there is otherwise found out too late to tell
        // the program. The console has one such file at a time.
        if let Ok(sending) = self.sending.try_lock()
            && sending.is_none()
        {
            let mut tree = lock(tree);
            tree.change(|remote, retries| {
                let probe = Sending::begin(remote, &path, 0, now(), None, retries);
                probe.map(|probe| probe.abort(remote))
            })
            .map_err(|e| match e {
                UploadError::Remote(e) => refusal(e),
                e => e.into(),
            })?;
        }
        let meta = Meta { len: 0, version: 0, modified: now() };
        let place: Place = Arc::new(Mutex::new(path.clone()));
        let draft = self.new_draft(place.clone(), None, meta)?;
        lock(&draft.state).changed();
        let mut slots = lock(&self.slots);
        if slots.get(&key(&path)).is_some_and(|s| s.opens > 0 || s.draft.is_some()) {
            // Someone has a file open that was there before.
            drop(slots);
            self.discard(&draft);
            return Err(ChangeError::Refused);
        }
        slots.insert(key(&path), Slot { opens: 1, path: place.clone(), draft: Some(draft) });
        Ok(Open { path: place, is_dir: false, meta })
    }

    pub fn create_folder<S: Store>(&self, tree: &Mutex<Tree<S>>, name: &str) -> Result<Open> {
        let _paths = self.while_paths_stay();
        let path = self.new_path(tree, name)?;
        let mut tree = lock(tree);
        tree.change(|remote, retries| once(remote, retries, |r, ticket| r.create_dir(ticket, &path)))
            .map_err(refusal)?;
        let meta = Meta { len: 0, version: 0, modified: now() };
        Ok(Open { path: self.opened(&path), is_dir: true, meta })
    }

    /// The path on the console for something new.
    fn new_path<S: Store>(&self, tree: &Mutex<Tree<S>>, name: &str) -> Result<String> {
        let (parent, last) = name.rsplit_once('\\').ok_or(ChangeError::BadName)?;
        if last.is_empty() || !is_usable(last) || last.contains([':', '/']) {
            return Err(ChangeError::BadName);
        }
        let mut tree = lock(tree);
        // The listing may be a little old.
        tree.forget();
        let parent = tree.find(parent)?;
        if !parent.is_dir {
            return Err(ChangeError::NoPath);
        }
        let path = format!("{}/{last}", parent.path.trim_end_matches('/'));
        let exists = tree.entries(&parent.path)?.iter().any(|e| fold(&e.name).eq(fold(last)));
        if exists || self.of(&path).is_some() {
            return Err(ChangeError::AlreadyExists);
        }
        Ok(path)
    }

    /// The draft of an open file, made from the console's file if necessary.
    fn draft<S: Store>(&self, tree: &Mutex<Tree<S>>, open: &Open, keeps_content: bool) -> Result<Arc<Draft>> {
        let _paths = self.while_paths_stay();
        let node = open.node();
        if let Some(draft) = self.of(&node.path) {
            return Ok(draft);
        }
        let place = {
            let mut slots = lock(&self.slots);
            let new = || Slot { opens: 0, path: open.path.clone(), draft: None };
            slots.entry(key(&node.path)).or_insert_with(new).path.clone()
        };
        let mut known = Known::nothing_of(node.meta);
        let draft = self.new_draft(place.clone(), None, node.meta)?;
        let copied = (|| {
            // What the program is about to replace must still be there then.
            while lock(tree).change(|r, retries| known.read_next(r, &node.path, retries))? {}
            let mut buf = vec![0; if keeps_content { PART } else { 0 }];
            let mut offset = 0;
            while keeps_content && offset < node.meta.len {
                let n = lock(tree).read(&node.path, node.meta.version, offset, &mut buf)?;
                if n == 0 {
                    return Err(RemoteError::Changed.into());
                }
                draft.store(offset, &buf[..n]).1?;
                offset += n as u64;
            }
            Ok(())
        })();
        if let Err(e) = copied {
            self.discard(&draft);
            return Err(e);
        }
        lock(&draft.state).old = Some(known);
        let mut slots = lock(&self.slots);
        let new = || Slot { opens: 0, path: place, draft: None };
        let slot = slots.entry(key(&node.path)).or_insert_with(new);
        if let Some(other) = &slot.draft {
            // Another program was faster.
            let other = other.clone();
            drop(slots);
            self.discard(&draft);
            return Ok(other);
        }
        slot.draft = Some(draft.clone());
        Ok(draft)
    }

    /// Empties a file that is about to get new content.
    pub fn overwrite<S: Store>(&self, tree: &Mutex<Tree<S>>, open: &Open) -> Result<Meta> {
        let draft = self.draft(tree, open, false)?;
        let mut state = lock(&draft.state);
        self.set_len(tree, &draft, &mut state, 0)?;
        Ok(draft.meta())
    }

    fn set_len<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        draft: &Draft,
        state: &mut State,
        len: u64,
    ) -> Result<()> {
        if len > draft.meta().len && len > lock(tree).volume()?.free {
            return Err(RemoteError::NoSpace.into());
        }
        self.stop_sending(tree, draft);
        // One without any content yet must not fail to become empty.
        if (len, draft.meta().len) != (0, 0) {
            draft.content.set_len(len)?;
        }
        draft.len.store(len, Ordering::SeqCst);
        draft.modified.store(now(), Ordering::SeqCst);
        state.changed();
        state.written.remove(len, u64::MAX);
        state.failed.remove(len, u64::MAX);
        state.is_announced = state.written.complete_until() < len;
        Ok(())
    }

    pub fn set_size<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        open: &Open,
        len: u64,
        is_allocation: bool,
    ) -> Result<()> {
        let node = open.node();
        let now = self.of(&node.path).map_or(node.meta, |d| d.meta()).len;
        if is_allocation && len >= now {
            let free = lock(tree).volume()?.free;
            return if len - now > free { Err(RemoteError::NoSpace.into()) } else { Ok(()) };
        }
        if len == now {
            return Ok(());
        }
        let draft = self.draft(tree, open, len != 0)?;
        self.set_len(tree, &draft, &mut lock(&draft.state), len)
    }

    /// Without `offset`, writes to the end. Returns how much was written, which is
    /// less only if the file must not grow.
    pub fn write<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        open: &Open,
        offset: Option<u64>,
        data: &[u8],
        may_grow: bool,
    ) -> Result<usize> {
        let draft = self.draft(tree, open, true)?;
        let mut state = lock(&draft.state);
        let len = draft.meta().len;
        let offset = offset.unwrap_or(len);
        let data = if may_grow { data } else { &data[..data.len().min(len.saturating_sub(offset) as usize)] };
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset.checked_add(data.len() as u64).ok_or(ChangeError::Refused)?;
        {
            // While another file is being sent, there is nothing to take back.
            let sending = self.sending.try_lock();
            let sent = sending.ok().and_then(|s| Some(s.as_ref().filter(|s| s.0 == draft.number)?.1.sent()));
            if end > len || sent.is_some_and(|sent| offset < sent) {
                self.stop_sending(tree, &draft);
            }
        }
        let (done, result) = draft.store(offset, data);
        let done_until = offset + done as u64;
        if done > 0 {
            draft.modified.store(now(), Ordering::SeqCst);
            state.changed();
            state.written.add(offset, done_until);
            state.failed.remove(offset, done_until);
        }
        if end > len {
            state.is_announced = false;
        }
        if let Err(e) = result {
            state.failed.add(done_until, end);
            return Err(e.into());
        }
        if state.is_announced
            && let Err(e) = self.send_early(tree, &draft, &mut state)
        {
            state.failed.add(offset, end);
            return Err(e);
        }
        Ok(data.len())
    }

    /// Sends what is there of a file whose length is known.
    fn send_early<S: Store>(&self, tree: &Mutex<Tree<S>>, draft: &Draft, state: &mut State) -> Result<()> {
        let (ready, len) = (state.written.complete_until(), draft.meta().len);
        if ready == len {
            return self.finish(tree, draft, state);
        }
        let Ok(mut sending) = self.sending.try_lock() else { return Ok(()) };
        // Those of others go first, as they may be about to be finished.
        if sending.as_ref().is_some_and(|(number, _)| *number != draft.number) {
            return Ok(());
        }
        let ready = ready - ready % PART as u64;
        if ready == 0 {
            return Ok(());
        }
        match self.send(tree, draft, state, &mut sending, ready) {
            // The console may have been restarted. It is all sent again at the end.
            Err(ChangeError::Upload(UploadError::Remote(RemoteError::NotFound | RemoteError::Failed(_)))) => {
                Ok(())
            }
            result => result,
        }
    }

    /// Sends the content up to `until`. If that fails, it starts anew next time.
    fn send<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        draft: &Draft,
        state: &State,
        sending: &mut Option<(u64, Sending)>,
        until: u64,
    ) -> Result<()> {
        if sending.as_ref().is_none_or(|(number, _)| *number != draft.number) {
            let other = sending.take();
            let Meta { len, modified, .. } = draft.meta();
            let path = lock(&draft.path).clone();
            let new = lock(tree).change(|remote, retries| {
                if let Some((_, other)) = other {
                    other.abort(remote);
                }
                Sending::begin(remote, &path, len, modified, state.old.clone(), retries)
            });
            *sending = Some((draft.number, new?));
        }
        let current = &mut sending.as_mut().expect("it was just made").1;
        let mut buf = vec![0; PART.min((until - current.sent()) as usize)];
        let mut result = Ok(());
        while result.is_ok() && current.sent() < until {
            let part = &mut buf[..PART.min((until - current.sent()) as usize)];
            result = draft.read(current.sent(), part).map_err(ChangeError::from);
            // Others can use the drive in between.
            for piece in part.chunks(PART / 4) {
                if result.is_ok() {
                    result = lock(tree).change(|r, _| current.append(r, piece)).map_err(ChangeError::from);
                }
            }
        }
        if result.is_err() {
            stop(tree, sending);
        }
        result
    }

    fn stop_sending<S: Store>(&self, tree: &Mutex<Tree<S>>, draft: &Draft) {
        // If it is locked, another file is being sent.
        if let Ok(mut sending) = self.sending.try_lock()
            && sending.as_ref().is_some_and(|(number, _)| *number == draft.number)
        {
            stop(tree, &mut sending);
        }
    }

    /// Makes the console's file the same as the draft.
    fn finish<S: Store>(&self, tree: &Mutex<Tree<S>>, draft: &Draft, state: &mut State) -> Result<()> {
        if !state.is_changed {
            return Ok(());
        }
        if !state.failed.0.is_empty() {
            return Err(ChangeError::Incomplete);
        }
        if let Some((changes, sent)) = &state.unsure {
            let path = lock(&draft.path).clone();
            let found = lock(tree).change(|r, retries| Known::read(r, &path, retries));
            let is_latest = *changes == state.changes;
            match found {
                Ok(found) if found.has_same_content(sent) => {
                    (state.old, state.unsure) = (Some(found), None);
                    if is_latest {
                        state.stored();
                        return Ok(());
                    }
                }
                // It was not stored. What is there is compared as always.
                Ok(_) | Err(RemoteError::NotFound) => state.unsure = None,
                Err(e) => return Err(e.into()),
            }
        }
        let mut sending = lock(&self.sending);
        let was_begun = sending.as_ref().is_some_and(|(number, _)| *number == draft.number);
        let known =
            match self.finish_once(tree, draft, state, &mut sending) {
                // The console may have been restarted since.
                Err(ChangeError::Upload(UploadError::Remote(
                    RemoteError::NotFound | RemoteError::Failed(_),
                ))) if was_begun => self.finish_once(tree, draft, state, &mut sending),
                result => result,
            }?;
        state.old = Some(known);
        state.stored();
        Ok(())
    }

    fn finish_once<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        draft: &Draft,
        state: &mut State,
        sending: &mut Option<(u64, Sending)>,
    ) -> Result<Known> {
        self.send(tree, draft, state, sending, draft.meta().len)?;
        let current = &mut sending.as_mut().expect("it was just sent").1;
        let mut store = || {
            // Others can use the drive in between.
            while lock(tree).change(|r, _| current.prepare(r))? {}
            lock(tree).change(|r, _| current.commit(r))?;
            while lock(tree).change(|r, _| current.confirm(r))? {}
            Ok(())
        };
        let result: std::result::Result<(), UploadError> = store();
        if let Err(e) = result {
            if matches!(e, UploadError::Remote(RemoteError::Unknown)) {
                state.unsure = Some((state.changes, current.content()));
            }
            stop(tree, sending);
            return Err(e.into());
        }
        let (_, done) = sending.take().expect("it was just committed");
        Ok(done.known())
    }

    /// Stores a file now, if there is anything to store.
    pub fn flush<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &Place) -> Result<()> {
        let draft = {
            let slots = lock(&self.slots);
            let slot = slots.get(&key(&lock(path))).filter(|s| Arc::ptr_eq(&s.path, path));
            slot.and_then(|s| s.draft.clone())
        };
        draft.map_or(Ok(()), |draft| self.finish(tree, &draft, &mut lock(&draft.state)))
    }

    /// Stores all files. If some of them fail, the others are stored nevertheless.
    pub fn flush_all<S: Store>(&self, tree: &Mutex<Tree<S>>) -> Result<()> {
        let drafts: Vec<_> = lock(&self.slots).values().filter_map(|s| s.draft.clone()).collect();
        let results: Vec<_> =
            drafts.iter().map(|draft| self.finish(tree, draft, &mut lock(&draft.state))).collect();
        results.into_iter().collect()
    }

    /// One of those who opened a file or folder is done with it. `has_written`
    /// tells whether it changed the file.
    pub fn cleaned_up<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &Place, has_written: bool) {
        let is_last = {
            let mut slots = lock(&self.slots);
            let slot = slots.get_mut(&key(&lock(path))).filter(|s| Arc::ptr_eq(&s.path, path));
            let Some(slot) = slot else { return };
            slot.opens = slot.opens.saturating_sub(1);
            slot.opens == 0
        };
        if is_last {
            self.closed(tree, path);
        } else if has_written {
            // If that fails, the last one tries again.
            let _ = self.flush(tree, path);
        }
    }

    /// Stores a file that nobody has open, and forgets its draft. Windows may
    /// still have written something after the last program was done.
    pub fn closed<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &Place) {
        let is_unused = |slot: &Slot| slot.opens == 0 && Arc::ptr_eq(&slot.path, path);
        if !lock(&self.slots).get(&key(&lock(path))).is_some_and(is_unused) {
            return;
        }
        let result = self.flush(tree, path);
        // It may have been opened again meanwhile.
        let slot = take_unused(&mut lock(&self.slots), path);
        let Some(draft) = slot.and_then(|slot| slot.draft) else { return };
        match result {
            Ok(()) => self.discard(&draft),
            Err(e) => self.keep(&draft, &e),
        }
    }

    fn keep(&self, draft: &Draft, why: &ChangeError) {
        let state = lock(&draft.state);
        let content = match draft.content.sync() {
            _ if !state.failed.0.is_empty() => Content::Part,
            Ok(()) => Content::Whole,
            Err(_) => Content::Unsure,
        };
        // Whatever failed later, the first question is whether it is there.
        let why = if state.unsure.is_some() { Why::Unknown } else { describe(why) };
        let path = lock(&draft.path).clone();
        (self.writing.report)(Failure {
            path,
            what: Task::Store { file: draft.place.clone(), content },
            why,
        });
    }

    /// Finishes everything at or below a path, before the path changes.
    fn settle<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &str) -> Result<()> {
        let folder = key(path);
        let drafts: Vec<_> = lock(&self.slots)
            .iter()
            .filter(|(k, _)| is_at_or_below(k, &folder))
            .filter_map(|(_, slot)| slot.draft.clone())
            .collect();
        drafts.iter().try_for_each(|draft| self.finish(tree, draft, &mut lock(&draft.state)))
    }

    /// Whether someone has something open below a folder.
    fn is_used_below(&self, path: &str) -> bool {
        let folder = key(path);
        lock(&self.slots).iter().any(|(k, s)| s.opens > 0 && *k != folder && is_at_or_below(k, &folder))
    }

    pub fn may_delete<S: Store>(&self, tree: &Mutex<Tree<S>>, open: &Open) -> Result<()> {
        let node = open.node();
        if node.path == "/" {
            return Err(ChangeError::Refused);
        }
        if !node.is_dir {
            return Ok(());
        }
        if self.is_used_below(&node.path) {
            return Err(ChangeError::NotEmpty);
        }
        self.settle(tree, &node.path)?;
        // Also counts what the drive does not show. The console looks again when
        // the folder is deleted.
        let page = lock(tree).change(|r, retries| retrying(r, retries, |r| r.list_page(&node.path, 0)))?;
        if page.total == 0 { Ok(()) } else { Err(ChangeError::NotEmpty) }
    }

    /// Moves something to the console's trash. It is too late to tell anyone who
    /// asked if that fails.
    ///
    /// If whoever deletes the file was still writing it, as `has_written` tells,
    /// only the new content goes. Windows does that when copying fails or is
    /// cancelled, and the file from before is worth more than its absence.
    pub fn delete<S: Store>(&self, tree: &Mutex<Tree<S>>, open: &Open, has_written: bool) {
        let _paths = self.paths.write().unwrap_or_else(PoisonError::into_inner);
        let node = open.node();
        let mut what = if node.is_dir { Subject::Folder } else { Subject::File(node.meta.version) };
        let fail = |why| (self.writing.report)(Failure { path: node.path.clone(), what: Task::Delete, why });
        let is_used = {
            let slots = lock(&self.slots);
            // Whoever deletes it still has it open.
            slots.get(&key(&node.path)).is_some_and(|s| !Arc::ptr_eq(&s.path, &open.path) || s.opens > 1)
        };
        if is_used || (node.is_dir && self.is_used_below(&node.path)) {
            return fail(Why::Other("another program uses it".into()));
        }
        if let Some(draft) = self.of(&node.path) {
            let mut state = lock(&draft.state);
            self.stop_sending(tree, &draft);
            let is_given_up = has_written && state.is_changed;
            if state.unsure.is_some() && !is_given_up {
                // What is there now may be what was sent, or the file from before.
                if let Err(e) = self.finish(tree, &draft, &mut state) {
                    drop(state);
                    return fail(describe(&e));
                }
            }
            state.is_changed = false;
            if is_given_up || state.old.is_none() {
                if state.unsure.is_some() {
                    // The console may have got it before it was given up.
                    fail(Why::Unknown);
                }
                return;
            }
            what = state.subject(open);
        }
        let result = lock(tree)
            .change(|remote, retries| once(remote, retries, |r, ticket| r.trash(ticket, &node.path, what)));
        if let Err(e) = result {
            fail(describe(&e.into()));
        }
    }

    /// Moves a file or folder.
    ///
    /// Nothing is moved while someone has something open that would be lost sight
    /// of: something below a folder, or the file that would be replaced.
    pub fn rename<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        open: &Open,
        name: &str,
        may_replace: bool,
    ) -> Result<()> {
        // This can take long, so it is done before others have to wait.
        self.settle(tree, &open.node().path)?;
        let _paths = self.paths.write().unwrap_or_else(PoisonError::into_inner);
        let node = open.node();
        if node.is_dir && self.is_used_below(&node.path) {
            return Err(ChangeError::Refused);
        }
        let (parent, last) = name.rsplit_once('\\').ok_or(ChangeError::BadName)?;
        if last.is_empty() || !is_usable(last) || last.contains([':', '/']) {
            return Err(ChangeError::BadName);
        }
        let to = {
            let mut tree = lock(tree);
            tree.forget();
            let parent = tree.find(parent)?;
            if !parent.is_dir {
                return Err(ChangeError::NoPath);
            }
            format!("{}/{last}", parent.path.trim_end_matches('/'))
        };
        if to == node.path {
            return Ok(());
        }
        let is_same = key(&to) == key(&node.path);
        let mut how = if is_same { Move::Respelling } else { Move::ToFree };
        if !is_same {
            if lock(&self.slots).get(&key(&to)).is_some_and(|s| s.opens > 0) {
                return Err(if may_replace { ChangeError::Refused } else { ChangeError::AlreadyExists });
            }
            // Nobody has it open, but it may not be stored yet.
            self.settle(tree, &to)?;
            let mut tree = lock(tree);
            tree.forget();
            match tree.find(name) {
                Ok(_) if !may_replace => return Err(ChangeError::AlreadyExists),
                Ok(target) if target.is_dir || node.is_dir => return Err(ChangeError::Refused),
                Ok(target) => how = Move::Replacing(target.meta.version),
                Err(LookupError::NoName) => {}
                Err(e) => return Err(e.into()),
            }
        }

        let draft = if node.is_dir { None } else { self.of(&node.path) };
        // Nobody changes the file while it is moved.
        let mut state = draft.as_ref().map(|draft| lock(&draft.state));
        let mut what = if node.is_dir { Subject::Folder } else { Subject::File(node.meta.version) };
        if node.is_dir {
            self.settle(tree, &node.path)?;
        } else if let (Some(draft), Some(state)) = (&draft, &mut state) {
            self.finish(tree, draft, state)?;
            what = state.subject(open);
        }
        let known = state.as_ref().and_then(|state| state.old.clone());
        let result = lock(tree).change(|remote, retries| {
            let Move::Replacing(old) = how else {
                return once(remote, retries, |r, ticket| r.rename(ticket, &node.path, what, &to, how))
                    .map(drop);
            };
            // What is moved has to be recognized before the old file is deleted.
            let known = known.map_or_else(|| Known::read(remote, &node.path, retries), Ok)?;
            if what != Subject::File(known.version()) {
                return Err(RemoteError::Changed);
            }
            move_over(remote, &node.path, &known, &to, old, retries)
        });
        if result == Err(RemoteError::Unknown) {
            let what = Task::Move { to: to.clone() };
            (self.writing.report)(Failure { path: node.path.clone(), what, why: Why::Unknown });
        }
        result.map_err(refusal)?;

        let mut slots = lock(&self.slots);
        let replaced = if is_same { None } else { slots.remove(&key(&to)) };
        let moved = slots.remove(&key(&node.path));
        lock(&open.path).clone_from(&to);
        slots.extend(moved.map(|slot| (key(&to), slot)));
        drop(slots);
        if let Some(draft) = &draft {
            let _ = (self.writing.note)(&draft.place, Some(&to));
        }
        // It has been stored, and whoever closed it finds nothing to do.
        if let Some(draft) = replaced.and_then(|slot| slot.draft) {
            self.discard(&draft);
        }
        Ok(())
    }
}

fn stop<S: Store>(tree: &Mutex<Tree<S>>, sending: &mut Option<(u64, Sending)>) {
    if let Some((_, sending)) = sending.take() {
        lock(tree).change(|remote, _| sending.abort(remote));
    }
}

fn describe(e: &ChangeError) -> Why {
    match e {
        ChangeError::AlreadyExists
        | ChangeError::Upload(
            UploadError::DestinationExists
            | UploadError::Remote(RemoteError::Changed | RemoteError::AlreadyExists | RemoteError::NotEmpty),
        ) => Why::Conflict,
        ChangeError::Upload(UploadError::Remote(RemoteError::NoSpace)) => Why::NoSpace,
        ChangeError::Upload(UploadError::Remote(RemoteError::Disconnected)) => Why::Disconnected,
        ChangeError::Upload(UploadError::Remote(RemoteError::Unknown)) => Why::Unknown,
        ChangeError::Incomplete => Why::Incomplete,
        ChangeError::Upload(e) => Why::Other(e.to_string()),
        _ => Why::Other("the console refused it".into()),
    }
}

/// The folder and the name of a path on the console.
fn split(path: &str) -> (String, String) {
    let (parent, name) = path.rsplit_once('/').unwrap_or_default();
    (if parent.is_empty() { "/".into() } else { parent.into() }, name.into())
}

impl Drop for Drafts {
    /// The drive is gone while programs still had files open.
    fn drop(&mut self) {
        let slots = std::mem::take(&mut *lock(&self.slots));
        for (_, slot) in slots {
            let Some(draft) = slot.draft else { continue };
            if lock(&draft.state).is_changed {
                self.keep(&draft, &RemoteError::Disconnected.into());
            } else {
                self.discard(&draft);
            }
        }
    }
}

#[cfg(test)]
mod tests;
