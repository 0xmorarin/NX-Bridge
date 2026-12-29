//! What programs do, without WinFsp, against the console's own code. Things go
//! wrong on purpose.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8};
use std::time::Duration;

use console_sim::Console;
use nxbridge_core::{Client, Connect, list_trash};
use tempfile::TempDir;

use super::*;

const COMMIT: u8 = 11;
const CREATE_DIR: u8 = 13;
const MOVE: u8 = 14;
const TRASH: u8 = 15;

/// Loses answers after the console has carried out the request.
#[derive(Default)]
struct Faults {
    /// The kind of the request whose answer is lost next, or 0.
    lost_kind: AtomicU8,
    is_lost: AtomicBool,
    /// There is no connection from then on.
    goes_offline: AtomicBool,
    is_offline: AtomicBool,
}

struct Network(SocketAddr, Arc<Faults>);
struct Stream(TcpStream, Arc<Faults>);

fn reset() -> io::Error {
    io::ErrorKind::ConnectionReset.into()
}

impl Connect for Network {
    type Stream = Stream;
    fn connect(&mut self) -> io::Result<Stream> {
        if self.1.is_offline.load(Ordering::SeqCst) {
            return Err(reset());
        }
        let stream = TcpStream::connect(self.0)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(Stream(stream, self.1.clone()))
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        if self.1.is_lost.swap(false, Ordering::SeqCst) {
            if self.1.goes_offline.load(Ordering::SeqCst) {
                self.1.is_offline.store(true, Ordering::SeqCst);
            }
            return Err(reset());
        }
        if self.1.is_offline.load(Ordering::SeqCst) { Err(reset()) } else { Ok(n) }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let lost = self.1.lost_kind.load(Ordering::SeqCst);
        // A request is written in one piece.
        if lost != 0 && buf.len() >= 12 && buf[8] == lost {
            self.1.lost_kind.store(0, Ordering::SeqCst);
            self.1.is_lost.store(true, Ordering::SeqCst);
        }
        self.0.write_all(buf).map(|()| buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Told = Arc<Mutex<Vec<Failure>>>;
type Notes = Arc<Mutex<HashMap<PathBuf, String>>>;

struct Bench {
    drafts: Drafts,
    tree: Mutex<Tree<Client<Network>>>,
    faults: Arc<Faults>,
    told: Told,
    notes: Notes,
    folder: TempDir,
    sd: TempDir,
    _console: Console,
}

impl Bench {
    fn new(files: &[(&str, &str)]) -> Self {
        let [sd, folder] = [(); 2].map(|()| TempDir::new().unwrap());
        for (path, data) in files {
            let path = sd.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        let console = Console::start(sd.path(), 1).unwrap();
        let (faults, told, notes) = (Arc::new(Faults::default()), Told::default(), Notes::default());
        let (tell, note) = (told.clone(), notes.clone());
        let writing = Writing {
            folder: folder.path().into(),
            note: Box::new(move |file, path| {
                match path {
                    Some(path) => drop(lock(&note).insert(file.into(), path.into())),
                    None => drop(lock(&note).remove(file).unwrap()),
                }
                Ok(())
            }),
            report: Box::new(move |failure| lock(&tell).push(failure)),
        };
        let client = Client::new(Network(console.addr, faults.clone()));
        let tree = Mutex::new(Tree::new(client, 1, Duration::ZERO));
        Self { drafts: Drafts::new(writing), tree, faults, told, notes, folder, sd, _console: console }
    }

    fn open(&self, name: &str) -> Open {
        let node = lock(&self.tree).find(name).unwrap();
        Open { path: self.drafts.opened(&node.path), is_dir: node.is_dir, meta: node.meta }
    }

    fn write(&self, open: &Open, data: &str) -> Result<usize> {
        self.drafts.write(&self.tree, open, None, data.as_bytes(), true)
    }

    fn close(&self, open: &Open, has_written: bool) {
        self.drafts.cleaned_up(&self.tree, &open.path, has_written);
        self.drafts.closed(&self.tree, &open.path);
    }

    fn rename(&self, open: &Open, name: &str) -> Result<()> {
        self.drafts.rename(&self.tree, open, name, true)
    }

    fn on_sd(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.sd.path().join(path)).ok()
    }

    /// Paths of what is in the trash.
    fn trash(&self) -> Vec<String> {
        let items = lock(&self.tree).change(list_trash).unwrap();
        let mut paths: Vec<_> = items.into_iter().map(|i| i.path.unwrap()).collect();
        paths.sort();
        paths
    }

    fn told(&self) -> Vec<Failure> {
        std::mem::take(&mut lock(&self.told))
    }

    /// The next answer to a request of this kind is lost, and maybe all after it.
    fn lose(&self, kind: u8, goes_offline: bool) {
        self.faults.goes_offline.store(goes_offline, Ordering::SeqCst);
        self.faults.lost_kind.store(kind, Ordering::SeqCst);
    }

    fn back_online(&self) {
        assert!(self.faults.is_offline.swap(false, Ordering::SeqCst), "nothing was lost");
    }

    /// Nothing is left on this computer.
    fn assert_clean(&self) {
        assert_eq!(fs::read_dir(self.folder.path()).unwrap().count(), 0);
        assert!(lock(&self.notes).is_empty() && lock(&self.drafts.slots).is_empty());
    }
}

fn is_unknown<T>(result: Result<T>) -> bool {
    matches!(result, Err(ChangeError::Upload(UploadError::Remote(RemoteError::Unknown))))
}

#[test]
fn a_lost_answer_is_asked_for_again() {
    let b = Bench::new(&[("a", "a"), ("b", "b"), ("c", "c")]);
    b.lose(MOVE, false);
    let a = b.open("\\a");
    b.rename(&a, "\\b").unwrap();
    assert_eq!((b.on_sd("a"), b.on_sd("b").as_deref()), (None, Some("a")));
    b.lose(MOVE, false);
    b.rename(&a, "\\B").unwrap();
    assert_eq!(b.on_sd("b").as_deref(), Some("a"));
    b.close(&a, false);

    b.lose(TRASH, false);
    let c = b.open("\\c");
    b.drafts.delete(&b.tree, &c, false);
    b.close(&c, false);
    b.lose(CREATE_DIR, false);
    b.close(&b.drafts.create_folder(&b.tree, "\\d").unwrap(), false);
    assert!(b.sd.path().join("d").is_dir());
    assert_eq!(b.trash(), ["/c"]);
    assert!(b.told().is_empty());
    b.assert_clean();
}

#[test]
fn what_nobody_can_tell_is_reported_as_unknown() {
    let b = Bench::new(&[("a", "a"), ("b", "b"), ("c", "c")]);
    b.lose(MOVE, true);
    let a = b.open("\\a");
    assert!(is_unknown(b.rename(&a, "\\b")));
    b.close(&a, false);
    b.back_online();
    let told = b.told();
    assert_eq!(told.len(), 1);
    assert_eq!((&*told[0].path, &told[0].why), ("/a", &Why::Unknown));
    assert_eq!(told[0].what, Task::Move { to: "/b".into() });
    // Nothing is taken back on a guess, and nothing is lost.
    assert_eq!((b.on_sd("b").as_deref(), b.trash()), (Some("a"), vec!["/b".to_string()]));

    b.lose(TRASH, true);
    let c = b.open("\\c");
    b.drafts.delete(&b.tree, &c, false);
    b.close(&c, false);
    b.back_online();
    let told = b.told();
    assert_eq!((told.len(), &told[0].what, &told[0].why), (1, &Task::Delete, &Why::Unknown));
    b.assert_clean();
}

#[test]
fn a_file_that_may_be_stored_is_looked_at() {
    // It was stored, and is not stored a second time. The old one stays in the trash,
    // as nobody was told where it is.
    let b = Bench::new(&[("f", "old")]);
    let f = b.open("\\f");
    b.write(&f, "+new").unwrap();
    b.lose(COMMIT, true);
    assert!(is_unknown(b.drafts.flush(&b.tree, &f.path)));
    b.back_online();
    b.close(&f, true);
    assert_eq!((b.on_sd("f").as_deref(), b.trash().len()), (Some("old+new"), 1));
    assert!(b.told().is_empty());
    b.assert_clean();

    // Programs go on writing meanwhile.
    let f = b.open("\\f");
    b.write(&f, "+1").unwrap();
    b.lose(COMMIT, true);
    assert!(is_unknown(b.drafts.flush(&b.tree, &f.path)));
    b.write(&f, "+2").unwrap();
    b.back_online();
    b.close(&f, true);
    assert_eq!(b.on_sd("f").as_deref(), Some("old+new+1+2"));
    assert!(b.told().is_empty());

    // Something else is there by then.
    let f = b.open("\\f");
    b.write(&f, "+3").unwrap();
    b.lose(COMMIT, true);
    assert!(is_unknown(b.drafts.flush(&b.tree, &f.path)));
    fs::write(b.sd.path().join("f"), "theirs").unwrap();
    b.back_online();
    b.close(&f, true);
    assert_eq!(b.on_sd("f").as_deref(), Some("theirs"));
    let told = b.told();
    assert_eq!((told.len(), &told[0].why), (1, &Why::Conflict));

    // The console does not come back.
    let f = b.open("\\f");
    b.write(&f, "+4").unwrap();
    b.lose(COMMIT, true);
    b.close(&f, true);
    let told = b.told();
    assert_eq!((told.len(), &told[0].why), (1, &Why::Unknown));
    let Task::Store { file, content: Content::Whole } = &told[0].what else { panic!("{told:?}") };
    assert_eq!(fs::read(file).unwrap(), b"theirs+4");
}

#[test]
fn a_file_that_was_given_up_may_be_there_nevertheless() {
    let b = Bench::new(&[]);
    let f = b.drafts.create_file(&b.tree, "\\f").unwrap();
    b.write(&f, "new").unwrap();
    b.lose(COMMIT, true);
    assert!(is_unknown(b.drafts.flush(&b.tree, &f.path)));
    b.back_online();
    b.drafts.delete(&b.tree, &f, true);
    b.close(&f, true);
    assert_eq!(b.on_sd("f").as_deref(), Some("new"));
    let told = b.told();
    assert_eq!((told.len(), &told[0].what, &told[0].why), (1, &Task::Delete, &Why::Unknown));
    b.assert_clean();
}

#[test]
fn all_who_have_a_file_open_follow_it() {
    let b = Bench::new(&[("f", "f"), ("d/x", "x")]);
    let (one, other) = (b.open("\\f"), b.open("\\F"));
    b.write(&other, "1").unwrap();
    b.rename(&one, "\\g").unwrap();
    // Someone makes another file at the old path.
    let new = b.drafts.create_file(&b.tree, "\\f").unwrap();
    b.write(&new, "another").unwrap();
    b.write(&other, "2").unwrap();
    b.write(&one, "3").unwrap();
    for open in [&one, &new, &other] {
        b.close(open, true);
    }
    assert_eq!((b.on_sd("g").as_deref(), b.on_sd("f").as_deref()), (Some("f123"), Some("another")));

    let (one, other) = (b.open("\\d"), b.open("\\d"));
    b.rename(&one, "\\e").unwrap();
    assert_eq!(other.node().path, "/e");
    b.close(&one, false);
    b.close(&other, false);
    assert!(b.told().is_empty());
    b.assert_clean();
}

#[test]
fn what_is_in_use_is_not_moved_or_deleted_with_something_else() {
    let b = Bench::new(&[("d/e/f", "f"), ("g", "g"), ("h", "h")]);
    let refused = |result| matches!(result, Err(ChangeError::Refused));
    let (d, inner) = (b.open("\\d"), b.open("\\d\\e\\f"));
    b.write(&inner, "1").unwrap();
    assert!(refused(b.rename(&d, "\\x")));
    assert!(matches!(b.drafts.may_delete(&b.tree, &d), Err(ChangeError::NotEmpty)));
    b.close(&inner, true);
    b.rename(&d, "\\x").unwrap();
    b.close(&d, false);
    assert_eq!(b.on_sd("x/e/f").as_deref(), Some("f1"));

    // The file that would be replaced has changes that are not stored.
    let (g, h) = (b.open("\\g"), b.open("\\h"));
    b.write(&h, "1").unwrap();
    assert!(refused(b.rename(&g, "\\h")));
    b.close(&h, true);
    assert_eq!((b.on_sd("g").as_deref(), b.on_sd("h").as_deref()), (Some("g"), Some("h1")));

    let other = b.open("\\g");
    b.drafts.delete(&b.tree, &g, false);
    assert_eq!((b.told().len(), b.on_sd("g").as_deref()), (1, Some("g")));
    b.close(&other, false);
    b.drafts.delete(&b.tree, &g, false);
    b.close(&g, false);
    assert_eq!((b.told().len(), b.on_sd("g")), (0, None));
    b.assert_clean();
}

#[test]
fn a_folder_that_got_content_is_not_deleted() {
    let b = Bench::new(&[]);
    let d = b.drafts.create_folder(&b.tree, "\\d").unwrap();
    b.drafts.may_delete(&b.tree, &d).unwrap();
    fs::write(b.sd.path().join("d/f"), "new").unwrap();
    b.drafts.delete(&b.tree, &d, false);
    b.close(&d, false);
    assert_eq!(b.on_sd("d/f").as_deref(), Some("new"));
    let told = b.told();
    assert_eq!((told.len(), &told[0].what, &told[0].why), (1, &Task::Delete, &Why::Conflict));
}

#[test]
fn only_what_was_opened_is_moved_or_deleted() {
    let b = Bench::new(&[("f", "seen"), ("g", "seen")]);
    let (f, g) = (b.open("\\f"), b.open("\\g"));
    for name in ["f", "g"] {
        fs::write(b.sd.path().join(name), "someone else's").unwrap();
    }
    assert!(b.rename(&f, "\\x").is_err());
    b.drafts.delete(&b.tree, &g, false);
    b.close(&f, false);
    b.close(&g, false);
    assert_eq!(b.told().len(), 1);
    for name in ["f", "g"] {
        assert_eq!(b.on_sd(name).as_deref(), Some("someone else's"));
    }
    assert!(b.trash().is_empty());
}

thread_local! {
    /// What comes of the next writes: how much works, or an error.
    static WRITES: RefCell<VecDeque<io::Result<usize>>> = const { RefCell::new(VecDeque::new()) };
    static SYNC_FAILS: RefCell<bool> = const { RefCell::new(false) };
}

struct Faulty(Box<dyn Storage>);

impl Storage for Faulty {
    fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.0.read(buf, offset)
    }
    fn write(&self, data: &[u8], offset: u64) -> io::Result<usize> {
        match WRITES.with_borrow_mut(VecDeque::pop_front) {
            None => self.0.write(data, offset),
            Some(Ok(0)) => Ok(0),
            Some(Ok(n)) => self.0.write(&data[..n.min(data.len())], offset),
            Some(Err(e)) => Err(e),
        }
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
    fn sync(&self) -> io::Result<()> {
        if SYNC_FAILS.with_borrow(|fails| *fails) { Err(io::Error::other("no")) } else { self.0.sync() }
    }
}

fn faulty() -> Bench {
    let mut b = Bench::new(&[("f", "old")]);
    b.drafts.create = |place| Ok(Box::new(Faulty(create_storage(place)?)));
    b
}

fn next_writes(results: impl IntoIterator<Item = io::Result<usize>>) {
    WRITES.with_borrow_mut(|writes| *writes = results.into_iter().collect());
}

#[test]
fn a_part_that_was_not_written_never_gets_to_the_console() {
    let full = || Err(io::ErrorKind::StorageFull.into());
    for results in
        [vec![Ok(0)], vec![full()], vec![Ok(2), Ok(0)], vec![Ok(2), full()], vec![Ok(1), Ok(1), full()]]
    {
        let written: usize = results.iter().filter_map(|r| r.as_ref().ok()).sum();
        let is_changed = written > 0;
        let b = faulty();
        let f = b.open("\\f");
        // Its content has been copied before anything fails.
        assert_eq!(b.drafts.write(&b.tree, &f, Some(0), b"o", true).unwrap(), 1);
        b.drafts.flush(&b.tree, &f.path).unwrap();
        next_writes(results);
        let result = b.write(&f, "12345");
        assert!(matches!(result, Err(ChangeError::Upload(UploadError::Local(_)))), "{result:?}");
        let flushed = b.drafts.flush(&b.tree, &f.path);
        assert_eq!(matches!(flushed, Err(ChangeError::Incomplete)), is_changed, "{flushed:?}");
        b.close(&f, true);
        assert_eq!(b.on_sd("f").as_deref(), Some("old"));
        let told = b.told();
        assert_eq!(told.len(), usize::from(is_changed));
        for failure in told {
            assert_eq!(failure.why, Why::Incomplete);
            let Task::Store { file, content: Content::Part } = failure.what else { panic!() };
            assert_eq!(fs::read(file).unwrap(), format!("old{}", &"12345"[..written]).as_bytes());
        }
    }
}

#[test]
fn a_program_can_write_a_part_again_or_do_without_it() {
    let b = faulty();
    let f = b.open("\\f");
    b.write(&f, "1").unwrap();
    next_writes([Ok(1), Ok(0)]);
    assert!(b.write(&f, "23").is_err());
    b.drafts.write(&b.tree, &f, Some(4), b"23", true).unwrap();
    b.drafts.flush(&b.tree, &f.path).unwrap();
    assert_eq!(b.on_sd("f").as_deref(), Some("old123"));
    next_writes([Ok(1), Ok(0)]);
    assert!(b.write(&f, "45").is_err());
    b.drafts.set_size(&b.tree, &f, 5, false).unwrap();
    b.close(&f, true);
    assert_eq!(b.on_sd("f").as_deref(), Some("old12"));
    assert!(b.told().is_empty());
    b.assert_clean();
}

#[test]
fn a_copy_that_was_told_to_have_failed_is_not_stored_later() {
    let b = Bench::new(&[("f", "old")]);
    let f = b.open("\\f");
    b.drafts.overwrite(&b.tree, &f).unwrap();
    b.drafts.set_size(&b.tree, &f, 3, false).unwrap();
    b.faults.is_offline.store(true, Ordering::SeqCst);
    // The last part of what was announced is sent before the answer.
    assert!(b.drafts.write(&b.tree, &f, Some(0), b"new", true).is_err());
    b.faults.is_offline.store(false, Ordering::SeqCst);
    b.close(&f, true);
    assert_eq!(b.on_sd("f").as_deref(), Some("old"));
    assert!(matches!(b.told()[..], [Failure { what: Task::Store { content: Content::Part, .. }, .. }]));
}

#[test]
fn content_that_may_not_be_safe_is_told_from_the_rest() {
    let b = faulty();
    let f = b.open("\\f");
    b.write(&f, "1").unwrap();
    b.faults.is_offline.store(true, Ordering::SeqCst);
    SYNC_FAILS.set(true);
    b.close(&f, true);
    SYNC_FAILS.set(false);
    let told = b.told();
    assert_eq!(told[0].why, Why::Disconnected);
    assert!(matches!(told[0].what, Task::Store { content: Content::Unsure, .. }));
}

#[test]
fn flushing_the_drive_stores_all_files() {
    let b = Bench::new(&[("a", "a"), ("b", "b"), ("c", "c")]);
    let open = ["\\a", "\\b", "\\c"].map(|name| b.open(name));
    for one in &open {
        b.write(one, "+").unwrap();
    }
    // One of them cannot be stored.
    fs::write(b.sd.path().join("b"), "theirs").unwrap();
    assert!(b.drafts.flush_all(&b.tree).is_err());
    assert_eq!(["a", "b", "c"].map(|f| b.on_sd(f).unwrap()), ["a+", "theirs", "c+"]);
    for one in &open {
        b.close(one, true);
    }
    assert_eq!(b.told().len(), 1);
}

#[test]
fn a_draft_needs_a_note() {
    let mut b = Bench::new(&[("f", "old")]);
    b.drafts.writing.note = Box::new(|_, _| Err(io::ErrorKind::StorageFull.into()));
    let f = b.open("\\f");
    assert!(b.write(&f, "1").is_err());
    assert!(b.drafts.create_file(&b.tree, "\\g").is_err());
    b.close(&f, true);
    assert_eq!((b.on_sd("f").as_deref(), b.told().len()), (Some("old"), 0));
    b.assert_clean();
}

#[test]
fn drafts_have_names_of_their_own() {
    let b = Bench::new(&[]);
    let meta = Meta { len: 0, version: 0, modified: 0 };
    let path: Place = Arc::new(Mutex::new("/f".into()));
    let one = b.drafts.new_draft(path.clone(), None, meta).unwrap();
    // As if the clock had been set back.
    b.drafts.next.store(one.number, Ordering::SeqCst);
    let other = b.drafts.new_draft(path, None, meta).unwrap();
    assert_ne!(one.place, other.place);
}

#[test]
fn ranges_are_joined_and_cut() {
    let mut ranges = Ranges::default();
    for (start, end) in [(5, 7), (0, 2), (2, 3), (9, 9), (10, 12)] {
        ranges.add(start, end);
    }
    let all = |r: &Ranges| r.0.iter().map(|(s, e)| (*s, *e)).collect::<Vec<_>>();
    assert_eq!((all(&ranges), ranges.complete_until()), (vec![(0, 3), (5, 7), (10, 12)], 3));
    ranges.remove(1, 6);
    assert_eq!(all(&ranges), [(0, 1), (6, 7), (10, 12)]);
    ranges.remove(7, 11);
    assert_eq!(all(&ranges), [(0, 1), (6, 7), (11, 12)]);
    ranges.remove(0, u64::MAX);
    assert!(all(&ranges).is_empty());
}
