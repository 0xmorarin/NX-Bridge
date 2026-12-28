//! Changing files on the console through the drive.
//!
//! What a program writes is collected in a file on this computer, and is sent
//! meanwhile if the program announced how long the file is going to be, as
//! copying does. Then the last of its writes fails if the console did not store
//! the file. Otherwise it is sent when the program flushes or closes the file,
//! and closing cannot fail. What could not be stored then stays on this computer
//! and is reported.
//!
//! On the console, a file is always replaced as a whole.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use nxbridge_core::{Entry, Known, Meta, RemoteError, Sending, Store, UploadError};

use crate::tree::{LookupError, Node, Tree, fold, is_usable};

/// How much is sent at a time while a program still writes.
const PART: usize = 1024 * 1024;

pub struct Writing {
    /// An existing folder for what is being written, on this computer.
    pub folder: PathBuf,
    /// Called if something could not be done after programs were told that it was.
    pub report: Box<dyn Fn(Failure) + Send + Sync>,
}

#[derive(Debug)]
pub struct Failure {
    /// Path on the console.
    pub path: String,
    /// Where the content is that the console does not have, or `None` if
    /// deleting failed.
    pub kept: Option<PathBuf>,
    pub why: Why,
}

/// Each program says it in the user's language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// Something else changed the file on the console, or made one at its path.
    Conflict,
    NoSpace,
    Disconnected,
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

/// A file that differs from the console's, or did while it was open.
pub struct Draft {
    number: u64,
    /// Has all of the file's content.
    content: File,
    place: PathBuf,
    len: AtomicU64,
    modified: AtomicU64,
    state: Mutex<State>,
}

struct State {
    path: String,
    /// What the console has, or `None` if it has no such file.
    old: Option<Known>,
    is_changed: bool,
    /// The program said how long the file is going to be, and has not written
    /// all of it yet.
    is_announced: bool,
    /// Start and end of what was written since then.
    written: BTreeMap<u64, u64>,
}

impl State {
    fn add_written(&mut self, mut start: u64, mut end: u64) {
        while let Some((&s, &e)) = self.written.range(..=end).next_back().filter(|(_, e)| **e >= start) {
            self.written.remove(&s);
            (start, end) = (start.min(s), end.max(e));
        }
        self.written.insert(start, end);
    }

    /// Up to where everything was written.
    fn complete_until(&self) -> u64 {
        self.written.get(&0).copied().unwrap_or(0)
    }
}

impl Draft {
    pub fn meta(&self) -> Meta {
        let (len, modified) = (self.len.load(Ordering::SeqCst), self.modified.load(Ordering::SeqCst));
        Meta { len, version: 0, modified }
    }

    pub fn read(&self, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
        while !buf.is_empty() {
            match self.content.seek_read(buf, offset)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => (offset, buf) = (offset + n as u64, &mut buf[n..]),
            }
        }
        Ok(())
    }

    fn store(&self, mut offset: u64, mut data: &[u8]) -> io::Result<()> {
        let end = offset + data.len() as u64;
        while !data.is_empty() {
            let n = self.content.seek_write(data, offset)?;
            (offset, data) = (offset + n as u64, &data[n..]);
        }
        self.len.fetch_max(end, Ordering::SeqCst);
        Ok(())
    }
}

/// How many programs have a file open, and its draft if it has one.
#[derive(Default)]
struct Slot {
    opens: usize,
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
}

impl Drafts {
    pub fn new(writing: Writing) -> Self {
        let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
        let (slots, sending) = (Mutex::default(), Mutex::default());
        Self { writing, slots, sending, next: AtomicU64::new(start) }
    }

    pub fn of(&self, path: &str) -> Option<Arc<Draft>> {
        lock(&self.slots).get(&key(path))?.draft.clone()
    }

    /// Adds what the console does not have yet to the listing of a folder.
    pub fn add_to(&self, folder: &str, entries: &mut Vec<Entry>) {
        let drafts: Vec<_> = lock(&self.slots).values().filter_map(|s| s.draft.clone()).collect();
        for draft in drafts {
            // Those at work with a file do not change its path.
            let Some((parent, name)) = self.path_of(&draft).map(|p| split(&p)) else { continue };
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

    /// The path of a draft that is still in use.
    fn path_of(&self, draft: &Draft) -> Option<String> {
        let slots = lock(&self.slots);
        slots.iter().find(|(_, s)| s.draft.as_ref().is_some_and(|d| d.number == draft.number)).map(
            |(k, _)| match draft.state.try_lock() {
                Ok(state) => state.path.clone(),
                Err(_) => k.clone(),
            },
        )
    }

    pub fn opened(&self, path: &str) {
        lock(&self.slots).entry(key(path)).or_default().opens += 1;
    }

    fn new_draft(&self, path: &str, old: Option<Known>, meta: Meta) -> io::Result<Arc<Draft>> {
        let number = self.next.fetch_add(1, Ordering::SeqCst);
        // Tells what it is, should it be left over after a crash.
        let name: String = split(path).1.chars().take(100).collect();
        let place = self.writing.folder.join(format!("{number:x} {name}"));
        let content = OpenOptions::new().read(true).write(true).create_new(true).open(&place)?;
        let state = State {
            path: path.into(),
            old,
            is_changed: false,
            is_announced: false,
            written: BTreeMap::new(),
        };
        Ok(Arc::new(Draft {
            number,
            content,
            place,
            len: AtomicU64::new(0),
            modified: AtomicU64::new(meta.modified),
            state: Mutex::new(state),
        }))
    }

    /// Creates a file, and opens it for the first time.
    pub fn create_file<S: Store>(&self, tree: &Mutex<Tree<S>>, name: &str) -> Result<Node> {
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
        let draft = self.new_draft(&path, None, meta)?;
        lock(&draft.state).is_changed = true;
        *lock(&self.slots).entry(key(&path)).or_default() = Slot { opens: 1, draft: Some(draft) };
        Ok(Node { path, is_dir: false, meta })
    }

    pub fn create_folder<S: Store>(&self, tree: &Mutex<Tree<S>>, name: &str) -> Result<Node> {
        let path = self.new_path(tree, name)?;
        let mut tree = lock(tree);
        tree.change(|remote, retries| {
            let mut tries = 0;
            let result = nxbridge_core::retrying(remote, retries, |r| {
                tries += 1;
                r.create_dir(&path)
            });
            // An earlier try may have been the one that made it.
            if tries > 1 && result == Err(RemoteError::AlreadyExists) { Ok(()) } else { result }
        })
        .map_err(refusal)?;
        Ok(Node { path, is_dir: true, meta: Meta { len: 0, version: 0, modified: now() } })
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
    fn draft<S: Store>(&self, tree: &Mutex<Tree<S>>, node: &Node, keeps_content: bool) -> Result<Arc<Draft>> {
        if let Some(draft) = self.of(&node.path) {
            return Ok(draft);
        }
        let mut known = Known::nothing_of(node.meta);
        let draft = self.new_draft(&node.path, None, node.meta)?;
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
                draft.store(offset, &buf[..n])?;
                offset += n as u64;
            }
            Ok(())
        })();
        if let Err(e) = copied {
            discard(draft);
            return Err(e);
        }
        lock(&draft.state).old = Some(known);
        let mut slots = lock(&self.slots);
        let slot = slots.entry(key(&node.path)).or_default();
        if let Some(other) = &slot.draft {
            // Another program was faster.
            let other = other.clone();
            drop(slots);
            discard(draft);
            return Ok(other);
        }
        slot.draft = Some(draft.clone());
        Ok(draft)
    }

    /// Empties a file that is about to get new content.
    pub fn overwrite<S: Store>(&self, tree: &Mutex<Tree<S>>, node: &Node) -> Result<Meta> {
        let draft = self.draft(tree, node, false)?;
        let mut state = lock(&draft.state);
        self.set_len(tree, &draft, &mut state, 0)?;
        state.is_changed = true;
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
        draft.content.set_len(len)?;
        draft.len.store(len, Ordering::SeqCst);
        draft.modified.store(now(), Ordering::SeqCst);
        state.is_changed = true;
        state.written.retain(|start, end| {
            *end = len.min(*end);
            *start < len
        });
        state.is_announced = state.complete_until() < len;
        Ok(())
    }

    pub fn set_size<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        node: &Node,
        len: u64,
        is_allocation: bool,
    ) -> Result<()> {
        let now = self.of(&node.path).map_or(node.meta, |d| d.meta()).len;
        if is_allocation && len >= now {
            let free = lock(tree).volume()?.free;
            return if len - now > free { Err(RemoteError::NoSpace.into()) } else { Ok(()) };
        }
        if len == now {
            return Ok(());
        }
        let draft = self.draft(tree, node, len != 0)?;
        self.set_len(tree, &draft, &mut lock(&draft.state), len)
    }

    /// Without `offset`, writes to the end. Returns how much was written, which is
    /// less only if the file must not grow.
    pub fn write<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        node: &Node,
        offset: Option<u64>,
        data: &[u8],
        may_grow: bool,
    ) -> Result<usize> {
        let draft = self.draft(tree, node, true)?;
        let mut state = lock(&draft.state);
        let len = draft.meta().len;
        let offset = offset.unwrap_or(len);
        let data = if may_grow { data } else { &data[..data.len().min(len.saturating_sub(offset) as usize)] };
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset + data.len() as u64;
        {
            // While another file is being sent, there is nothing to take back.
            let sending = self.sending.try_lock();
            let sent = sending.ok().and_then(|s| Some(s.as_ref().filter(|s| s.0 == draft.number)?.1.sent()));
            if end > len || sent.is_some_and(|sent| offset < sent) {
                self.stop_sending(tree, &draft);
            }
        }
        draft.store(offset, data)?;
        draft.modified.store(now(), Ordering::SeqCst);
        state.is_changed = true;
        if end > len {
            state.is_announced = false;
        }
        state.add_written(offset, end);
        if state.is_announced {
            self.send_early(tree, &draft, &mut state)?;
        }
        Ok(data.len())
    }

    /// Sends what is there of a file whose length is known.
    fn send_early<S: Store>(&self, tree: &Mutex<Tree<S>>, draft: &Draft, state: &mut State) -> Result<()> {
        let (ready, len) = (state.complete_until(), draft.meta().len);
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
            let new = lock(tree).change(|remote, retries| {
                if let Some((_, other)) = other {
                    other.abort(remote);
                }
                Sending::begin(remote, &state.path, len, modified, state.old.clone(), retries)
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
        (state.is_changed, state.is_announced) = (false, false);
        state.written.clear();
        Ok(())
    }

    fn finish_once<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        draft: &Draft,
        state: &State,
        sending: &mut Option<(u64, Sending)>,
    ) -> Result<Known> {
        self.send(tree, draft, state, sending, draft.meta().len)?;
        let current = &mut sending.as_mut().expect("it was just sent").1;
        let result = loop {
            // Others can use the drive in between.
            let is_more = lock(tree).change(|r, _| current.prepare(r));
            match is_more {
                Ok(true) => {}
                Ok(false) => break lock(tree).change(|r, _| current.commit(r)),
                Err(e) => break Err(e),
            }
        };
        if let Err(e) = result {
            stop(tree, sending);
            return Err(e.into());
        }
        let (_, done) = sending.take().expect("it was just committed");
        Ok(lock(tree).change(|r, _| done.known(r))?)
    }

    /// Stores a file now, if there is anything to store.
    pub fn flush<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &str) -> Result<()> {
        match self.of(path) {
            Some(draft) => self.finish(tree, &draft, &mut lock(&draft.state)),
            None => Ok(()),
        }
    }

    /// One of those who opened a file is done with it. `has_written` tells
    /// whether it changed the file.
    pub fn cleaned_up<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &str, has_written: bool) {
        let is_last = match lock(&self.slots).get_mut(&key(path)) {
            Some(slot) => {
                slot.opens = slot.opens.saturating_sub(1);
                slot.opens == 0
            }
            None => false,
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
    pub fn closed<S: Store>(&self, tree: &Mutex<Tree<S>>, path: &str) {
        let is_open = |slot: &Slot| slot.opens > 0;
        if lock(&self.slots).get(&key(path)).is_none_or(is_open) {
            return;
        }
        let result = self.flush(tree, path);
        let draft = {
            let mut slots = lock(&self.slots);
            // It may have been opened again meanwhile.
            if slots.get(&key(path)).is_none_or(is_open) {
                return;
            }
            slots.remove(&key(path)).and_then(|slot| slot.draft)
        };
        let Some(draft) = draft else { return };
        match result {
            Ok(()) => discard(draft),
            Err(e) => self.keep(&draft, &e),
        }
    }

    fn keep(&self, draft: &Draft, why: &ChangeError) {
        let path = lock(&draft.state).path.clone();
        let _ = draft.content.sync_all();
        (self.writing.report)(Failure { path, kept: Some(draft.place.clone()), why: describe(why) });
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

    pub fn may_delete<S: Store>(&self, tree: &Mutex<Tree<S>>, node: &Node) -> Result<()> {
        if node.path == "/" {
            return Err(ChangeError::Refused);
        }
        if !node.is_dir {
            return Ok(());
        }
        self.settle(tree, &node.path)?;
        // Also counts what the drive does not show.
        let page = lock(tree)
            .change(|r, retries| nxbridge_core::retrying(r, retries, |r| r.list_page(&node.path, 0)))?;
        if page.total == 0 { Ok(()) } else { Err(ChangeError::NotEmpty) }
    }

    /// Moves something to the console's trash. It is too late to tell anyone who
    /// asked if that fails.
    ///
    /// If whoever deletes the file was still writing it, as `has_written` tells,
    /// only the new content goes. Windows does that when copying fails or is
    /// cancelled, and the file from before is worth more than its absence.
    pub fn delete<S: Store>(&self, tree: &Mutex<Tree<S>>, node: &Node, has_written: bool) {
        if let Some(draft) = self.of(&node.path) {
            let mut state = lock(&draft.state);
            self.stop_sending(tree, &draft);
            let is_given_up = has_written && state.is_changed;
            state.is_changed = false;
            if is_given_up || state.old.is_none() {
                return;
            }
        }
        let result = lock(tree).change(|remote, retries| {
            let mut tries = 0;
            let result = nxbridge_core::retrying(remote, retries, |r| {
                tries += 1;
                r.trash(&node.path)
            });
            // An earlier try may have been the one that did it.
            if tries > 1 && result == Err(RemoteError::NotFound) { Ok(()) } else { result }
        });
        if let Err(e) = result {
            (self.writing.report)(Failure { path: node.path.clone(), kept: None, why: describe(&e.into()) });
        }
    }

    /// Moves a file or folder, and returns its new path. A file that is replaced
    /// goes to the console's trash.
    pub fn rename<S: Store>(
        &self,
        tree: &Mutex<Tree<S>>,
        node: &Node,
        name: &str,
        may_replace: bool,
    ) -> Result<String> {
        self.settle(tree, &node.path)?;
        let (to, target) = {
            let (parent, last) = name.rsplit_once('\\').ok_or(ChangeError::BadName)?;
            if last.is_empty() || !is_usable(last) || last.contains([':', '/']) {
                return Err(ChangeError::BadName);
            }
            let mut tree = lock(tree);
            tree.forget();
            let parent = tree.find(parent)?;
            let to = format!("{}/{last}", parent.path.trim_end_matches('/'));
            match tree.find(name) {
                Ok(target) => (to, Some(target)),
                Err(LookupError::NoName) => (to, None),
                Err(e) => return Err(e.into()),
            }
        };
        if to == node.path {
            return Ok(to);
        }
        let is_same = key(&to) == key(&node.path);
        if let Some(target) = target.as_ref().filter(|_| !is_same) {
            if !may_replace {
                return Err(ChangeError::AlreadyExists);
            }
            if target.is_dir || node.is_dir {
                return Err(ChangeError::Refused);
            }
            self.settle(tree, &target.path)?;
        }
        let mut guard = lock(tree);
        guard
            .change(|remote, retries| {
                if is_same {
                    // Only the spelling changes, and the console sees the same name.
                    let between = format!("{to}.nxb{:x}", self.next.fetch_add(1, Ordering::SeqCst));
                    move_to(remote, &node.path, &between, retries)?;
                    return move_to(remote, &between, &to, retries)
                        .inspect_err(|_| drop(move_to(remote, &between, &node.path, retries)));
                }
                let Some(target) = target else { return move_to(remote, &node.path, &to, retries) };
                nxbridge_core::retrying(remote, retries, |r| r.trash(&target.path))?;
                move_to(remote, &node.path, &to, retries).inspect_err(|_| {
                    // If this fails as well, it is still in the trash.
                    let _ = take_back(remote, &target.path, retries);
                })
            })
            .map_err(refusal)?;
        drop(guard);
        let (old, new) = (key(&node.path), key(&to));
        let mut slots = lock(&self.slots);
        if let Some(slot) = slots.remove(&old) {
            if let Some(draft) = &slot.draft {
                lock(&draft.state).path.clone_from(&to);
            }
            slots.insert(new, slot);
        }
        Ok(to)
    }
}

fn move_to<S: Store>(
    remote: &mut S,
    from: &str,
    to: &str,
    retries: u32,
) -> std::result::Result<(), RemoteError> {
    let mut tries = 0;
    let result = nxbridge_core::retrying(remote, retries, |r| {
        tries += 1;
        r.rename(from, to)
    });
    // An earlier try may have been the one that did it. Then there is nothing
    // left to move.
    if tries > 1 && result == Err(RemoteError::NotFound) { Ok(()) } else { result }
}

/// Restores what was deleted last from a path.
fn take_back<S: Store>(remote: &mut S, path: &str, retries: u32) -> std::result::Result<(), RemoteError> {
    let mut last = None;
    let mut next = Some(0);
    while let Some(first) = next {
        let page = nxbridge_core::retrying(remote, retries, |r| r.trash_page(first))?;
        for item in page.items {
            if item.path.as_deref() == Some(path)
                && last.is_none_or(|(time, id)| (item.removed, item.id) > (time, id))
            {
                last = Some((item.removed, item.id));
            }
        }
        next = page.next;
    }
    let (_, id) = last.ok_or(RemoteError::NotFound)?;
    remote.restore(id, path)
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
            | UploadError::Remote(RemoteError::Changed | RemoteError::AlreadyExists),
        ) => Why::Conflict,
        ChangeError::Upload(UploadError::Remote(RemoteError::NoSpace)) => Why::NoSpace,
        ChangeError::Upload(UploadError::Remote(RemoteError::Disconnected)) => Why::Disconnected,
        ChangeError::Upload(e) => Why::Other(e.to_string()),
        _ => Why::Other("the console refused it".into()),
    }
}

/// The folder and the name of a path on the console.
fn split(path: &str) -> (String, String) {
    let (parent, name) = path.rsplit_once('/').unwrap_or_default();
    (if parent.is_empty() { "/".into() } else { parent.into() }, name.into())
}

/// Deletes what is not needed any more.
fn discard(draft: Arc<Draft>) {
    let place = draft.place.clone();
    drop(draft);
    let _ = fs::remove_file(place);
}

impl Drop for Drafts {
    /// The drive is gone while programs still had files open.
    fn drop(&mut self) {
        for (_, slot) in std::mem::take(&mut *lock(&self.slots)) {
            let Some(draft) = slot.draft else { continue };
            if lock(&draft.state).is_changed {
                self.keep(&draft, &RemoteError::Disconnected.into());
            } else {
                discard(draft);
            }
        }
    }
}
