//! The computer's code against the console's code.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use console_sim::Console;
use nxbridge_core::{
    Client, Connect, DownloadError, Known, Move, Options, Remote, RemoteError, Sending, Store, Subject,
    TrashItem, UploadError, download, list, list_trash, move_over, once, replace, upload,
};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

/// Each thing done once, to whatever is at the path now.
trait Now: Store + Sized {
    fn subject(&mut self, path: &str) -> Subject {
        match self.stat(path) {
            Ok(meta) => Subject::File(meta.version),
            Err(RemoteError::NotFound) => Subject::File(0),
            Err(_) => Subject::Folder,
        }
    }
    fn trash_now(&mut self, path: &str) -> Result<u64, RemoteError> {
        let what = self.subject(path);
        once(self, 0, |r, ticket| r.trash(ticket, path, what))
    }
    fn rename_now(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        let what = self.subject(from);
        once(self, 0, |r, ticket| r.rename(ticket, from, what, to, Move::ToFree))
            .map(|old| assert_eq!(old, None))
    }
    fn create_dir_now(&mut self, path: &str) -> Result<(), RemoteError> {
        once(self, 0, |r, ticket| r.create_dir(ticket, path))
    }
    fn restore_now(&mut self, id: u64, path: &str) -> Result<(), RemoteError> {
        once(self, 0, |r, ticket| r.restore(ticket, id, path))
    }
    fn purge_now(&mut self, id: u64) -> Result<(), RemoteError> {
        once(self, 0, |r, ticket| r.purge(ticket, id))
    }
}

impl<S: Store> Now for S {}

/// Connections that are cut after a number of bytes in either direction.
struct Cutting {
    addr: SocketAddr,
    /// Bytes allowed for each connection; the last one repeats.
    budgets: Vec<usize>,
    next: usize,
}

struct CutStream {
    stream: TcpStream,
    left: RefCell<usize>,
}

impl CutStream {
    /// Returns how much of `want` may pass.
    fn allow(&self, want: usize) -> io::Result<usize> {
        let mut left = self.left.borrow_mut();
        if *left == 0 {
            let _ = self.stream.shutdown(Shutdown::Both);
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        let n = want.min(*left);
        *left -= n;
        Ok(n)
    }
}

impl Read for CutStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.allow(buf.len())?;
        let got = self.stream.read(&mut buf[..n])?;
        *self.left.borrow_mut() += n - got;
        Ok(got)
    }
}

impl Write for CutStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.allow(buf.len())?;
        self.stream.write_all(&buf[..n]).map(|()| n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Connect for Cutting {
    type Stream = CutStream;
    fn connect(&mut self) -> io::Result<CutStream> {
        let stream = TcpStream::connect(self.addr)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let budget = self.budgets[self.next.min(self.budgets.len() - 1)];
        self.next += 1;
        Ok(CutStream { stream, left: RefCell::new(budget) })
    }
}

struct Bench {
    console: Console,
    sd: TempDir,
    pc: TempDir,
}

impl Bench {
    fn new() -> Self {
        let sd = TempDir::new().unwrap();
        let console = Console::start(sd.path(), 1000).unwrap();
        Self { console, sd, pc: TempDir::new().unwrap() }
    }

    fn client(&self) -> Client<Cutting> {
        self.cut_after(vec![usize::MAX])
    }

    fn cut_after(&self, budgets: Vec<usize>) -> Client<Cutting> {
        let mut client = Client::new(Cutting { addr: self.console.addr, budgets, next: 0 });
        client.reconnect().unwrap();
        client
    }

    fn source(&self, data: &[u8]) -> PathBuf {
        let path = self.pc.path().join("source");
        fs::write(&path, data).unwrap();
        path
    }

    /// Nothing may be left of uploads that have ended.
    fn assert_no_leftovers(&self) {
        let dir = self.sd.path().join("nxbridge");
        assert!(!dir.exists() || fs::read_dir(dir).unwrap().next().is_none());
    }
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn names(client: &mut Client<Cutting>, path: &str) -> HashSet<String> {
    list(client, path, 2).unwrap().into_iter().map(|e| e.name).collect()
}

#[test]
fn files_survive_the_round_trip() {
    let b = Bench::new();
    fs::create_dir_all(b.sd.path().join("ゲーム/セーブ データ")).unwrap();
    let mut c = b.client();
    for len in [0, 1, 65_535, 65_536, 65_537, 1 << 20, (1 << 20) + 1, 3_000_000] {
        let data = sample(len);
        let path = format!("/ゲーム/セーブ データ/{len}.bin");
        let sent = upload(&mut c, &b.source(&data), &path, 2).unwrap();
        assert!(fs::read(b.sd.path().join(&path[1..])).unwrap() == data);

        let back = b.pc.path().join(format!("{len}.bin"));
        let received = download(&mut c, &path, &back, Options::default()).unwrap();
        assert_eq!(sent, received);
        assert!(fs::read(back).unwrap() == data);
    }
    b.assert_no_leftovers();
    assert_eq!(c.volume().unwrap().free, 32 << 30);
    c.ping().unwrap();
}

#[test]
fn a_small_upload_survives_a_cut_at_every_byte() {
    let b = Bench::new();
    let source = b.source(b"important");
    // Measured generously; later cuts simply never happen.
    for cut in 38..420 {
        let name = format!("{cut}.bin");
        upload(&mut b.cut_after(vec![cut, usize::MAX]), &source, &format!("/{name}"), 3)
            .unwrap_or_else(|e| panic!("cut after {cut} bytes: {e}"));
        assert_eq!(fs::read(b.sd.path().join(name)).unwrap(), b"important");
    }
    b.assert_no_leftovers();
}

#[test]
fn large_transfers_survive_many_cuts() {
    let b = Bench::new();
    let data = sample(6_000_000);
    // Always enough for one request, so that every connection makes progress.
    let budgets: Vec<_> = (1..60).map(|i| 80_000 + i * 7919 % 150_000).collect();
    let mut c = b.cut_after(budgets);
    upload(&mut c, &b.source(&data), "/large.bin", 5).unwrap();
    let back = b.pc.path().join("back");
    download(&mut c, "/large.bin", &back, Options::default()).unwrap();
    assert!(fs::read(back).unwrap() == data);
}

#[test]
fn lists_large_folders() {
    let b = Bench::new();
    let dir = b.sd.path().join("many");
    fs::create_dir(&dir).unwrap();
    // Long names, so that several pages are needed.
    let expected: HashSet<String> = (0..1500).map(|i| format!("{}{i}", "長い名前".repeat(20))).collect();
    for (i, name) in expected.iter().enumerate() {
        match i % 10 {
            0 => fs::create_dir(dir.join(name)).unwrap(),
            _ => fs::write(dir.join(name), vec![0; i % 7]).unwrap(),
        }
    }
    assert_eq!(names(&mut b.client(), "/many"), expected);
    let budgets: Vec<_> = (1..40).map(|i| 80_000 + i * 7919 % 50_000).collect();
    assert_eq!(names(&mut b.cut_after(budgets), "/many"), expected);

    let mut c = b.client();
    for e in list(&mut c, "/many", 2).unwrap() {
        let meta = fs::metadata(dir.join(&e.name)).unwrap();
        assert_eq!(e.is_dir, meta.is_dir());
        if !e.is_dir {
            assert_eq!(e.meta, c.stat(&format!("/many/{}", e.name)).unwrap());
            assert_eq!(e.meta.len, meta.len());
        }
    }
}

#[test]
fn a_folder_that_shrinks_between_pages_is_noticed() {
    let b = Bench::new();
    for i in 0..500 {
        fs::write(b.sd.path().join(format!("{}{i}", "長い名前".repeat(20))), b"").unwrap();
    }
    let mut c = b.client();
    let page = c.list_page("/", 0).unwrap();
    assert!(page.total == 500 && page.entries.len() < 400);
    // The console starts over, as another folder was listed in between.
    fs::create_dir(b.sd.path().join("other")).unwrap();
    c.list_page("/other", 0).unwrap();
    for e in &page.entries {
        fs::remove_file(b.sd.path().join(&e.name)).unwrap();
    }
    assert_ne!(c.list_page("/", page.entries.len() as u32).unwrap().total, page.total);
}

#[test]
fn the_internal_directory_cannot_be_seen_or_changed() {
    let b = Bench::new();
    fs::create_dir(b.sd.path().join("nxbridge")).unwrap();
    fs::write(b.sd.path().join("nxbridge/secret"), b"secret").unwrap();
    fs::write(b.sd.path().join("visible"), b"").unwrap();
    let mut c = b.client();
    assert_eq!(names(&mut c, "/"), HashSet::from(["visible".to_string()]));
    for dir in ["/nxbridge", "/NXBridge", "/ｎｘｂｒｉｄｇｅ"] {
        let file = format!("{dir}/secret");
        assert_eq!(c.stat(&file), Err(RemoteError::NotFound));
        assert_eq!(c.read_at(&file, 0, 0, &mut [0; 8]), Err(RemoteError::NotFound));
        assert_eq!(c.list_page(dir, 0), Err(RemoteError::NotFound));
        assert!(c.trash_now(dir).is_err() && c.trash_now(&file).is_err());
        assert!(c.rename_now(&file, "/stolen").is_err() && c.rename_now("/visible", &file).is_err());
        assert!(c.rename_now(dir, "/stolen").is_err() && c.create_dir_now(&format!("{dir}/sub")).is_err());
        assert!(c.begin_replacing(&file, 0, 1, 0).is_err());
        for path in [dir.to_string(), format!("{dir}/new")] {
            assert!(matches!(c.begin(&path, 1, 0), Err(RemoteError::Failed(_))), "{path}");
        }
    }
    assert_eq!(fs::read(b.sd.path().join("nxbridge/secret")).unwrap(), b"secret");
}

#[test]
fn paths_cannot_leave_the_sd_card() {
    let b = Bench::new();
    let mut c = b.client();
    for path in
        ["", "/", "x", "/..", "/../x", "/a/../../x", "/a//b", "/a/", "/C:/x", "/a\\..\\x", "/a\0b", "/x."]
    {
        assert!(c.stat(path).is_err(), "{path:?}");
        assert!(c.begin(path, 1, 0).is_err(), "{path:?}");
        assert!(c.read_at(path, 0, 0, &mut [0; 8]).is_err(), "{path:?}");
        assert!(c.trash_now(path).is_err() && c.create_dir_now(path).is_err(), "{path:?}");
        assert!(c.rename_now(path, "/ok").is_err() && c.rename_now("/ok", path).is_err(), "{path:?}");
    }
    c.ping().unwrap();
}

#[test]
fn never_replaces_or_misplaces_a_file() {
    let b = Bench::new();
    fs::write(b.sd.path().join("keep"), b"keep me").unwrap();
    fs::create_dir(b.sd.path().join("folder")).unwrap();
    let source = b.source(b"new");
    let mut c = b.client();
    for path in ["/keep", "/folder"] {
        assert!(matches!(upload(&mut c, &source, path, 0), Err(UploadError::DestinationExists)));
    }
    for path in ["/missing/file", "/keep/file"] {
        assert!(matches!(upload(&mut c, &source, path, 0), Err(UploadError::Remote(RemoteError::NotFound))));
    }

    // Another program creates the file during the transfer.
    let id = c.begin("/rival", 0, 0).unwrap();
    fs::write(b.sd.path().join("rival"), b"rival").unwrap();
    assert_eq!(c.commit(id), Err(RemoteError::AlreadyExists));
    c.abort(id).unwrap();
    assert_eq!(fs::read(b.sd.path().join("rival")).unwrap(), b"rival");
    assert_eq!(fs::read(b.sd.path().join("keep")).unwrap(), b"keep me");
    b.assert_no_leftovers();
}

#[test]
fn incomplete_or_damaged_files_never_appear() {
    let b = Bench::new();
    let mut c = b.client();
    let id = c.begin("/partial", 10, 0).unwrap();
    c.append(id, 0, b"12345").unwrap();
    assert!(c.append(id, 0, b"12345").is_err(), "sent twice");
    assert!(c.append(id, 6, b"7890").is_err(), "leaves a gap");
    assert!(c.append(id, 5, b"678901").is_err(), "too long");
    assert!(c.check(id, 0, 6).is_err(), "not stored yet");
    assert!(c.commit(id).is_err());
    assert_eq!(c.stored(id), Ok(5));
    // A new upload takes the place of the unfinished one.
    let next = c.begin("/other", 1, 0).unwrap();
    assert_ne!(id, next);
    assert_eq!(c.stored(id), Err(RemoteError::NotFound));
    c.abort(next).unwrap();

    b.console.knobs.decay.store(true, Ordering::SeqCst);
    assert!(matches!(upload(&mut c, &b.source(b"data"), "/decayed", 2), Err(UploadError::Corrupt)));

    b.console.knobs.free.store(3, Ordering::SeqCst);
    let result = upload(&mut c, &b.source(b"data"), "/big", 2);
    assert!(matches!(result, Err(UploadError::Remote(RemoteError::NoSpace))));
    assert_eq!(names(&mut c, "/"), HashSet::new());
    b.assert_no_leftovers();
}

#[test]
fn a_read_only_console_stores_nothing() {
    let sd = TempDir::new().unwrap();
    fs::create_dir(sd.path().join("nxbridge")).unwrap();
    fs::write(sd.path().join("nxbridge/incoming.tmp"), b"not ours to delete").unwrap();
    let console = Console::start_read_only(sd.path()).unwrap();
    let mut c = Client::new(Cutting { addr: console.addr, budgets: vec![usize::MAX], next: 0 });
    c.reconnect().unwrap();
    assert!(matches!(c.begin("/new", 1, 0), Err(RemoteError::Failed(why)) if why.contains("turned off")));
    fs::write(sd.path().join("f"), b"f").unwrap();
    assert!(
        c.trash_now("/f").is_err() && c.rename_now("/f", "/g").is_err() && c.create_dir_now("/d").is_err()
    );
    let version = c.stat("/f").unwrap().version;
    assert!(c.begin_replacing("/f", version, 1, 0).is_err());
    assert!(c.restore_now(1, "/g").is_err() && c.purge_now(1).is_err());
    assert_eq!(c.trash_page(0).unwrap().items, []);
    assert_eq!(fs::read(sd.path().join("f")).unwrap(), b"f");
    fs::remove_file(sd.path().join("f")).unwrap();
    for id in [0, 1] {
        assert_eq!(c.append(id, 0, b"x"), Err(RemoteError::NotFound));
        assert_eq!(c.commit(id), Err(RemoteError::NotFound));
        c.abort(id).unwrap();
    }
    assert_eq!(names(&mut c, "/"), HashSet::new());
    assert!(sd.path().join("nxbridge/incoming.tmp").exists());
}

/// Changes a file so that neither its length nor its time tells.
fn overwrite_unseen(path: &Path, content: &[u8]) {
    let before = fs::metadata(path).unwrap();
    assert_eq!(before.len(), content.len() as u64);
    fs::write(path, content).unwrap();
    fs::File::options().write(true).open(path).unwrap().set_modified(before.modified().unwrap()).unwrap();
}

/// What is in the trash: why, where it was, and its content if it is a file.
fn trash_of(sd: &Path) -> Vec<(char, String, Option<Vec<u8>>)> {
    let Ok(dir) = fs::read_dir(sd.join("nxbridge/trash")) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in dir {
        let entry = entry.unwrap().path();
        if entry.join("item").exists() {
            let info = fs::read(entry.join("info")).unwrap();
            let path = String::from_utf8(info[41..].to_vec()).unwrap();
            found.push((info[40].into(), path, fs::read(entry.join("item")).ok()));
        }
    }
    found.sort();
    found
}

fn trash_items(c: &mut impl Store) -> Vec<TrashItem> {
    list_trash(c, 0).unwrap()
}

/// Puts a folder with a file into the trash. Only empty ones get there now.
fn trash_tree(sd: &Path, c: &mut impl Store, path: &str) -> u64 {
    fs::create_dir(sd.join(&path[1..])).unwrap();
    let id = c.trash_now(path).unwrap();
    fs::write(sd.join(format!("nxbridge/trash/{id:016x}/item/f")), b"inside").unwrap();
    id
}

#[test]
fn the_trash_can_be_listed_restored_and_emptied() {
    let b = Bench::new();
    let mut c = b.client();
    let at = |p: &str| b.sd.path().join(p);
    assert_eq!(trash_items(&mut c), []);
    fs::write(at("f"), b"old").unwrap();
    trash_tree(b.sd.path(), &mut c, "/d");
    c.trash_now("/f").unwrap();
    fs::write(at("f"), b"new").unwrap();

    let items = trash_items(&mut c);
    assert_eq!(items.len(), 2);
    let dir = items.iter().find(|i| i.is_dir).unwrap();
    let file = items.iter().find(|i| !i.is_dir).unwrap();
    assert_eq!((dir.path.as_deref(), dir.replaced), (Some("/d"), false));
    assert_eq!((file.path.as_deref(), file.replaced, file.len), (Some("/f"), false, 3));
    assert!(file.removed > 0);

    // Nothing is overwritten, and the item stays if it cannot be restored.
    assert_eq!(c.restore_now(file.id, "/f"), Err(RemoteError::AlreadyExists));
    assert!(c.restore_now(file.id, "/nxbridge/x").is_err() && c.restore_now(file.id, "/Nintendo/x").is_err());
    assert_eq!(c.restore_now(file.id, "/missing/f"), Err(RemoteError::NotFound));
    c.restore_now(file.id, "/f.old").unwrap();
    assert_eq!((fs::read(at("f")).unwrap(), fs::read(at("f.old")).unwrap()), (b"new".into(), b"old".into()));
    c.restore_now(dir.id, "/d").unwrap();
    assert_eq!(fs::read(at("d/f")).unwrap(), b"inside");
    assert_eq!(trash_items(&mut c), []);
    assert_eq!(c.restore_now(dir.id, "/x"), Err(RemoteError::NotFound));

    assert_eq!(c.trash_now("/d"), Err(RemoteError::NotEmpty));
    fs::remove_file(at("d/f")).unwrap();
    c.trash_now("/d").unwrap();
    // An item stays usable if the record of where it was is damaged.
    let id = trash_items(&mut c)[0].id;
    fs::write(at(&format!("nxbridge/trash/{id:016x}/info")), b"D../x").unwrap();
    let item = trash_items(&mut c).remove(0);
    // That is no failure of the storage, and the user can still save it.
    assert_eq!((item.path, item.is_unclear), (None, false));
    c.purge_now(id).unwrap();
    assert_eq!(c.purge_now(id), Err(RemoteError::NotFound));
    assert_eq!(fs::read_dir(at("nxbridge/trash")).unwrap().count(), 0);
    assert_eq!(names(&mut c, "/"), HashSet::from(["f".into(), "f.old".into()]));
}

#[test]
fn a_full_trash_is_listed_completely() {
    let b = Bench::new();
    let mut c = b.client();
    let name = "n".repeat(200);
    let expected: HashSet<_> = (0..400).map(|i| format!("/{name}{i}")).collect();
    for path in &expected {
        fs::write(b.sd.path().join(&path[1..]), b"x").unwrap();
        c.trash_now(path).unwrap();
    }
    assert!(c.trash_page(0).unwrap().next.is_some());
    let items = trash_items(&mut c);
    assert_eq!(items.len(), 400);
    assert_eq!(items.into_iter().map(|i| i.path.unwrap()).collect::<HashSet<_>>(), expected);
}

#[test]
fn losing_power_while_restoring_or_emptying_is_harmless() {
    let mut partly = 0;
    for changes in 0..8 {
        for purge in [false, true] {
            let b = Bench::new();
            let mut c = b.client();
            fs::write(b.sd.path().join("other"), b"other").unwrap();
            trash_tree(b.sd.path(), &mut c, "/d");
            c.trash_now("/other").unwrap();
            let items = trash_items(&mut c);
            let id = items.iter().find(|i| i.is_dir).unwrap().id;
            b.console.knobs.changes.store(changes, Ordering::SeqCst);
            let done = if purge { c.purge_now(id) } else { c.restore_now(id, "/d") }.is_ok();

            let mut c = restart(b.sd.path(), 7000);
            let items = trash_items(&mut c);
            let left = items.iter().any(|i| i.id == id);
            let why = format!("after {changes} changes, purge: {purge}");
            assert!(items.iter().any(|i| i.path.as_deref() == Some("/other")), "{why}");
            assert!(!done || !left, "{why}");
            if purge {
                assert!(!b.sd.path().join("d").exists(), "{why}");
                if left {
                    // Nothing has gone unless it says so, and then the rest
                    // cannot be taken for something complete.
                    let partial = items.iter().any(|i| i.id == id && i.is_partial);
                    partly += u32::from(partial);
                    let trash = b.sd.path().join(format!("nxbridge/trash/{id:016x}"));
                    assert_eq!(trash.join("item/f").exists(), !partial, "{why}");
                    if partial {
                        assert_eq!(c.restore_now(id, "/d"), Err(RemoteError::Partial), "{why}");
                    }
                    c.purge_now(id).unwrap();
                }
            } else {
                assert_ne!(b.sd.path().join("d/f").exists(), left, "{why}");
                if left {
                    c.restore_now(id, "/d").unwrap();
                }
                assert_eq!(fs::read(b.sd.path().join("d/f")).unwrap(), b"inside", "{why}");
            }
            assert_eq!(trash_items(&mut c).len(), 1, "{why}");
        }
    }
    assert!(partly > 0);
}

/// A record as the console stores it: checksum of the rest, id, more.
fn record(id: u64, more: &[u8]) -> Vec<u8> {
    let rest = [&id.to_le_bytes(), more].concat();
    [&Sha256::digest(&rest)[..], &rest].concat()
}

/// Leaves things as if power was lost before the new version was in place.
fn interrupted(info: &[u8], replacing: &[u8]) -> Bench {
    let b = Bench::new();
    let entry = b.sd.path().join("nxbridge/trash/0000000000000007");
    fs::create_dir_all(&entry).unwrap();
    fs::create_dir(b.sd.path().join("Nintendo")).unwrap();
    fs::write(entry.join("item"), b"old").unwrap();
    fs::write(entry.join("info"), info).unwrap();
    fs::write(b.sd.path().join("nxbridge/replacing"), replacing).unwrap();
    b
}

#[test]
fn a_replacement_is_undone_only_by_intact_records() {
    let (info, replacing) = (record(7, b"R/f"), record(7, b""));
    let undone = |info: &[u8], replacing: &[u8]| {
        let b = interrupted(info, replacing);
        let mut c = restart(b.sd.path(), 7000);
        let back = fs::read(b.sd.path().join("f")).is_ok_and(|f| f == b"old");
        let items = trash_items(&mut c);
        // Whatever the records say, the file is in one of the two places, and
        // nothing else appears.
        assert_eq!(items.len(), usize::from(!back));
        assert_eq!(fs::read_dir(b.sd.path()).unwrap().count(), 2 + usize::from(back));
        assert_eq!(fs::read_dir(b.sd.path().join("Nintendo")).unwrap().count(), 0);
        if !back {
            c.restore_now(7, "/mine").unwrap();
            assert_eq!(fs::read(b.sd.path().join("mine")).unwrap(), b"old");
        }
        // It does not stay in the way.
        c.create_dir_now("/new").unwrap();
        back
    };
    assert!(undone(&info, &replacing));
    for i in 0..info.len() {
        let mut damaged = info.clone();
        damaged[i] ^= 1;
        assert!(!undone(&damaged, &replacing), "byte {i} of the entry");
        assert!(!undone(&info[..i], &replacing), "the first {i} bytes of the entry");
    }
    for i in 0..replacing.len() {
        let mut damaged = replacing.clone();
        damaged[i] ^= 1;
        assert!(!undone(&info, &damaged), "byte {i} of the note");
        assert!(!undone(&info, &replacing[..i]), "the first {i} bytes of the note");
    }
    // Records that are intact, but not from a replacement of such a file.
    for (id, more) in [
        (8, &b"R/f"[..]),
        (7, b"D/f"),
        (7, b"X/f"),
        (7, b"R/"),
        (7, b"R/../f"),
        (7, b"R/Nintendo/f"),
        (7, b"R/nxbridge/f"),
        (7, b"R/boot.dat"),
    ] {
        assert!(!undone(&record(id, more), &replacing), "{id} {more:?}");
    }
}

#[test]
fn folders_the_console_needs_are_protected() {
    let b = Bench::new();
    let mut c = b.client();
    let at = |p: &str| b.sd.path().join(p);
    for dir in ["Nintendo/Contents", "emuMMC/RAW1", "atmosphere/contents", "bootloader", "config/nx-bridge"] {
        fs::create_dir_all(at(dir)).unwrap();
    }
    fs::write(at("Nintendo/f"), b"f").unwrap();
    fs::write(at("atmosphere/f"), b"f").unwrap();
    fs::write(at("atmosphere/package3"), b"f").unwrap();
    let version = c.stat("/Nintendo/f").unwrap().version;
    for dir in [
        "/Nintendo",
        "/nintendo",
        "/emuMMC",
        "/atmosphere",
        "/ATMOSPHERE",
        "/bootloader",
        "/config",
        "/atmosphere/contents",
    ] {
        assert!(matches!(c.trash_now(dir), Err(RemoteError::Failed(_))), "{dir}");
        assert!(matches!(c.rename_now(dir, "/x"), Err(RemoteError::Failed(_))), "{dir}");
    }
    for path in
        ["/Nintendo/f", "/Nintendo/Contents", "/emuMMC/RAW1", "/config/nx-bridge", "/atmosphere/package3"]
    {
        assert!(matches!(c.trash_now(path), Err(RemoteError::Failed(_))), "{path}");
        assert!(matches!(c.rename_now(path, "/x"), Err(RemoteError::Failed(_))), "{path}");
    }
    assert!(c.begin("/config/nx-bridge/lifecycle.log", 0, 0).is_err());
    assert!(c.create_dir_now("/Nintendo/new").is_err() && c.begin("/Nintendo/new", 0, 0).is_err());
    assert!(c.begin_replacing("/Nintendo/f", version, 0, 0).is_err());
    assert!(c.begin_replacing("/atmosphere/package3", version, 0, 0).is_err());
    assert!(c.rename_now("/atmosphere/f", "/Nintendo/g").is_err());

    // Reading them, and managing the rest, is fine.
    assert_eq!(names(&mut c, "/Nintendo").len(), 2);
    c.create_dir_now("/atmosphere/contents/new").unwrap();
    c.trash_now("/atmosphere/f").unwrap();
}

#[test]
fn folders_and_files_can_be_moved() {
    let b = Bench::new();
    let mut c = b.client();
    let at = |p: &str| b.sd.path().join(p);
    c.create_dir_now("/a").unwrap();
    c.create_dir_now("/a/新しい").unwrap();
    assert_eq!(c.create_dir_now("/a"), Err(RemoteError::AlreadyExists));
    assert_eq!(c.create_dir_now("/missing/b"), Err(RemoteError::NotFound));
    fs::write(at("a/新しい/f"), b"f").unwrap();
    fs::write(at("keep"), b"keep").unwrap();

    c.rename_now("/a/新しい", "/b").unwrap();
    c.rename_now("/b/f", "/b/g").unwrap();
    assert_eq!(fs::read(at("b/g")).unwrap(), b"f");
    assert_eq!(c.rename_now("/b/g", "/keep"), Err(RemoteError::AlreadyExists));
    assert_eq!(c.rename_now("/none", "/x"), Err(RemoteError::NotFound));
    assert!(
        matches!(c.rename_now("/b", "/b/c"), Err(RemoteError::Failed(why)) if why.contains("into itself"))
    );
    c.rename_now("/b", "/bc").unwrap();
    assert_eq!(fs::read(at("keep")).unwrap(), b"keep");
    assert_eq!(names(&mut c, "/"), HashSet::from(["a".into(), "bc".into(), "keep".into()]));
}

#[test]
fn deleted_things_move_to_the_trash() {
    let b = Bench::new();
    let mut c = b.client();
    fs::create_dir_all(b.sd.path().join("d/e")).unwrap();
    fs::write(b.sd.path().join("d/e/f"), b"inside").unwrap();
    for content in [b"1", b"2"] {
        fs::write(b.sd.path().join("f"), content).unwrap();
        c.trash_now("/f").unwrap();
    }
    // What is in a folder is not deleted with it.
    assert_eq!(c.trash_now("/d"), Err(RemoteError::NotEmpty));
    fs::remove_file(b.sd.path().join("d/e/f")).unwrap();
    c.trash_now("/d/e").unwrap();
    c.trash_now("/d").unwrap();
    assert_eq!(c.trash_now("/f"), Err(RemoteError::NotFound));
    assert_eq!(names(&mut c, "/"), HashSet::new());
    let trash = trash_of(b.sd.path());
    assert_eq!(
        trash,
        [
            ('D', "/d".into(), None),
            ('D', "/d/e".into(), None),
            ('D', "/f".into(), Some(b"1".into())),
            ('D', "/f".into(), Some(b"2".into())),
        ]
    );
}

#[test]
fn a_file_that_was_replaced_is_gone() {
    let b = Bench::new();
    let mut c = b.client();
    let file = b.sd.path().join("f");
    fs::write(&file, b"old").unwrap();
    let known = Known::read(&mut c, "/f", 2).unwrap();
    replace(&mut c, &b.source(b"newer"), "/f", &known, 2).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"newer");
    assert!(trash_of(b.sd.path()).is_empty());

    // Neither a file nobody has seen nor a folder is replaced.
    let source = b.source(b"x");
    let result = replace(&mut c, &source, "/f", &known, 2);
    assert!(matches!(result, Err(UploadError::Remote(RemoteError::Changed))));
    let version = c.stat("/f").unwrap().version;
    let id = c.begin_replacing("/f", version, 0, 0).unwrap();
    fs::write(&file, b"changed meanwhile").unwrap();
    assert_eq!(c.commit(id), Err(RemoteError::Changed));
    c.abort(id).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"changed meanwhile");
    assert_eq!(c.begin_replacing("/none", 0, 0, 0), Err(RemoteError::NotFound));
    c.create_dir_now("/d").unwrap();
    assert!(c.begin_replacing("/d", 0, 0, 0).is_err());
    assert!(trash_of(b.sd.path()).is_empty());
}

/// A program on the console uses the file in the worst moments.
#[test]
fn an_old_version_goes_only_after_the_new_one_is_seen() {
    for is_move in [false, true] {
        let b = Bench::new();
        let mut c = b.client();
        let at = |p: &str| b.sd.path().join(p);
        fs::write(at("f"), b"old").unwrap();
        fs::write(at("g"), b"new").unwrap();
        let mut go = || {
            if is_move {
                let Subject::File(version) = c.subject("/f") else { panic!() };
                let what = c.subject("/g");
                let known = Known::read(&mut c, "/g", 0).unwrap();
                assert_eq!(what, Subject::File(known.version()));
                return move_over(&mut c, "/g", &known, "/f", version, 0);
            }
            let known = Known::read(&mut c, "/f", 0).unwrap();
            match replace(&mut c, &b.source(b"new"), "/f", &known, 0) {
                Err(UploadError::Remote(e)) => Err(e),
                Err(UploadError::DestinationExists) => Err(RemoteError::AlreadyExists),
                result => {
                    result.unwrap();
                    Ok(())
                }
            }
        };
        // It writes to it right before it is moved away: that stays.
        *b.console.knobs.on_move.lock().unwrap() = Some(Box::new(|is_done, from, _| {
            if !is_done && from.ends_with("f") {
                fs::write(from, b"written by a game").unwrap();
            }
        }));
        assert_eq!(go(), Err(RemoteError::Changed));
        assert_eq!(fs::read(at("f")).unwrap(), b"written by a game");
        assert_eq!(fs::read(at("g")).unwrap(), b"new");
        assert!(trash_of(b.sd.path()).is_empty());
        // It makes another file in the place, as long as the new one: both stay.
        *b.console.knobs.on_move.lock().unwrap() = Some(Box::new(|is_done, from, _| {
            if is_done && from.ends_with("f") {
                fs::write(from, b"its").unwrap();
            }
        }));
        assert_eq!(go(), Err(RemoteError::AlreadyExists));
        assert_eq!(fs::read(at("f")).unwrap(), b"its");
        let kept = ('R', "/f".into(), Some(b"written by a game".into()));
        assert_eq!(trash_of(b.sd.path()), std::slice::from_ref(&kept));
        // The new one is not there as it should be: the old one can be restored.
        *b.console.knobs.on_move.lock().unwrap() = Some(Box::new(|is_done, _, to| {
            if is_done && to.ends_with("f") {
                fs::write(to, b"something else").unwrap();
            }
        }));
        match go() {
            Err(RemoteError::Failed(why)) if is_move => assert!(why.contains("was moved"), "{why}"),
            result => assert_eq!(result, Err(RemoteError::Unknown)),
        }
        let kept = [('R', "/f".into(), Some(b"its".into())), kept];
        assert_eq!(trash_of(b.sd.path()), kept);
        assert!(!at("nxbridge/replacing").exists());
        // The same, but as long as the new one and at the same time.
        fs::write(at("g"), b"new").unwrap();
        *b.console.knobs.on_move.lock().unwrap() = Some(Box::new(|is_done, _, to| {
            if is_done && to.ends_with("f") {
                overwrite_unseen(to, b"its");
            }
        }));
        assert_eq!(go(), Err(RemoteError::Unknown));
        assert_eq!(fs::read(at("f")).unwrap(), b"its");
        let mut kept = kept.to_vec();
        kept.insert(1, ('R', "/f".into(), Some(b"something else".into())));
        assert_eq!(trash_of(b.sd.path()), kept);
        fs::write(at("f"), b"the last").unwrap();
        assert!(!at("nxbridge/replacing").exists());
        // The old one cannot be deleted: it stays there too.
        fs::write(at("g"), b"new").unwrap();
        let knobs = b.console.knobs.clone();
        *b.console.knobs.on_move.lock().unwrap() = Some(Box::new(move |is_done, _, to| {
            if is_done && to.ends_with("f") {
                knobs.changes.store(0, Ordering::SeqCst);
            }
        }));
        go().unwrap();
        b.console.knobs.changes.store(u64::MAX, Ordering::SeqCst);
        *b.console.knobs.on_move.lock().unwrap() = None;
        assert_eq!(fs::read(at("f")).unwrap(), b"new");
        fs::write(at("g"), b"new").unwrap();
        go().unwrap();
        let mut all = trash_of(b.sd.path());
        all.retain(|item| !kept.contains(item));
        assert_eq!(all, [('R', "/f".into(), Some(b"the last".into()))]);
        assert!(!at("nxbridge/replacing").exists());
    }
}

/// The length and the time are those of the new file: only the content tells.
#[test]
fn what_took_the_place_of_a_new_file_is_never_taken_for_it() {
    // A new file and a new version, with the change in the last of several parts.
    let new = [vec![b'n'; 1024 * 1024], b"new".to_vec()].concat();
    let its = [vec![b'n'; 1024 * 1024], b"its".to_vec()].concat();
    for exists in [false, true] {
        let b = Bench::new();
        let mut c = b.client();
        let file = b.sd.path().join("f");
        let taken = its.clone();
        *b.console.knobs.on_move.lock().unwrap() = Some(Box::new(move |is_done, _, to| {
            if is_done && to.ends_with("f") {
                overwrite_unseen(to, &taken);
            }
        }));
        let result = if exists {
            fs::write(&file, b"old").unwrap();
            let old = Known::read(&mut c, "/f", 0).unwrap();
            replace(&mut c, &b.source(&new), "/f", &old, 0)
        } else {
            upload(&mut c, &b.source(&new), "/f", 0)
        };
        assert!(matches!(result, Err(UploadError::Remote(RemoteError::Unknown))), "{result:?}");
        assert!(fs::read(&file).unwrap() == its);
        let kept = [('R', "/f".into(), Some(b"old".into()))];
        assert_eq!(trash_of(b.sd.path()), kept[..usize::from(exists)]);
    }
}

#[test]
fn a_change_that_leaves_length_and_time_alone_is_noticed() {
    let b = Bench::new();
    let mut c = b.client();
    let file = b.sd.path().join("f");
    // The last byte of the second block.
    let mut content = vec![1u8; 2 * 1024 * 1024 + 5];
    fs::write(&file, &content).unwrap();
    let time = fs::metadata(&file).unwrap().modified().unwrap();
    let known = Known::read(&mut c, "/f", 0).unwrap();
    let version = c.stat("/f").unwrap().version;
    let set_time = || fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();

    for at in [0, 2 * 1024 * 1024 - 1, content.len() - 1] {
        content[at] ^= 1;
        fs::write(&file, &content).unwrap();
        set_time();
        assert_eq!(c.stat("/f").unwrap().version, version);
        let result = replace(&mut c, &b.source(b"new"), "/f", &known, 2);
        assert!(matches!(result, Err(UploadError::Remote(RemoteError::Changed))));
        assert!(fs::read(&file).unwrap() == content && trash_of(b.sd.path()).is_empty());
        content[at] ^= 1;
    }
    fs::write(&file, &content).unwrap();
    set_time();
    replace(&mut c, &b.source(b"new"), "/f", &known, 0).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"new");

    // The console does not vouch for what is not there, or is not shown.
    let version = c.stat("/f").unwrap().version;
    assert_eq!(c.digest("/f", version, 1, 2), Ok(Sha256::digest(b"ew").into()));
    assert_eq!(c.digest("/f", version, 1, 3), Err(RemoteError::Changed));
    assert_eq!(c.digest("/f", version + 1, 1, 2), Err(RemoteError::Changed));
    assert!(c.digest("/f", version, 0, 1024 * 1024 + 1).is_err());
    fs::write(b.sd.path().join("nxbridge/console.key"), b"key").unwrap();
    assert_eq!(c.digest("/nxbridge/console.key", 0, 0, 3), Err(RemoteError::NotFound));
}

#[test]
fn a_replacement_survives_a_cut_at_every_byte() {
    let b = Bench::new();
    let source = b.source(b"new");
    for cut in 38..800 {
        let name = format!("{cut}.bin");
        // Of the same length, so that only the content tells them apart.
        fs::write(b.sd.path().join(&name), b"old").unwrap();
        let path = format!("/{name}");
        let mut c = b.cut_after(vec![cut, usize::MAX]);
        let known = Known::read(&mut c, &path, 3).unwrap();
        replace(&mut c, &source, &path, &known, 3).unwrap_or_else(|e| panic!("cut after {cut} bytes: {e}"));
        assert_eq!(fs::read(b.sd.path().join(name)).unwrap(), b"new");
    }
    assert!(trash_of(b.sd.path()).is_empty());
}

/// Loses the first connection after some bytes, and finds the console restarted
/// when it connects again.
struct Restarting<'a> {
    first: Cutting,
    sd: &'a Path,
    second: Option<Console>,
}

impl Connect for Restarting<'_> {
    type Stream = CutStream;
    fn connect(&mut self) -> io::Result<CutStream> {
        if self.first.next == 0 {
            return self.first.connect();
        }
        if self.second.is_none() {
            // Wait until the console is done with the lost connection.
            let addr = self.first.addr;
            Client::new(Cutting { addr, budgets: vec![usize::MAX], next: 0 }).reconnect().unwrap();
            self.second = Some(Console::start(self.sd, 9000)?);
        }
        let addr = self.second.as_ref().unwrap().addr;
        Cutting { addr, budgets: vec![usize::MAX], next: 0 }.connect()
    }
}

#[test]
fn a_file_counts_as_stored_only_if_its_content_is_right() {
    for replacing in [false, true] {
        let (mut confirmed, mut refused) = (0, 0);
        let b = Bench::new();
        let source = b.source(b"new");
        for cut in 38..800 {
            let file = b.sd.path().join(format!("{cut}.bin"));
            let path = format!("/{cut}.bin");
            let first = Cutting { addr: b.console.addr, budgets: vec![cut], next: 0 };
            let connector = Restarting { first, sd: b.sd.path(), second: None };
            let result = if replacing {
                // Neither length nor version tells this one from the new one.
                fs::write(&file, b"old").unwrap();
                let known = Known::read(&mut b.client(), &path, 0).unwrap();
                let mut c = Client::new(connector);
                c.reconnect().unwrap();
                replace(&mut c, &source, &path, &known, 3)
            } else {
                let mut c = Client::new(connector);
                c.reconnect().unwrap();
                upload(&mut c, &source, &path, 3)
            };
            let stored = fs::read(&file).is_ok_and(|content| content == b"new");
            assert_eq!(result.is_ok(), stored, "cut after {cut} bytes: {result:?}");
            *(if stored { &mut confirmed } else { &mut refused }) += 1;
        }
        assert!(confirmed > 0 && refused > 0, "{confirmed} {refused}");
    }
}

/// Starts the console again and connects to it.
fn restart(sd: &Path, first_id: u64) -> Client<Cutting> {
    let console = Console::start(sd, first_id).unwrap();
    let mut c = Client::new(Cutting { addr: console.addr, budgets: vec![usize::MAX], next: 0 });
    c.reconnect().unwrap();
    c
}

#[test]
fn losing_power_never_loses_a_file() {
    let mut outcomes = HashSet::new();
    let (mut gaps, mut left) = (0, 0);
    for changes in 0..40 {
        for again in [None, Some(0), Some(1), Some(2)] {
            let b = Bench::new();
            let at = |p: &str| b.sd.path().join(p);
            fs::write(at("replaced"), b"old").unwrap();
            fs::create_dir(at("deleted")).unwrap();
            let mut c = b.client();
            let known = Known::read(&mut c, "/replaced", 0).unwrap();
            b.console.knobs.changes.store(changes, Ordering::SeqCst);
            let replaced = replace(&mut c, &b.source(b"new"), "/replaced", &known, 0).is_ok();
            let deleted = c.trash_now("/deleted").is_ok();

            gaps += u32::from(!at("replaced").exists());

            // Power may be lost once more while the console recovers.
            if let Some(changes) = again {
                Client::new(Cutting {
                    addr: Console::start_with(b.sd.path(), 6000, changes).unwrap().addr,
                    budgets: vec![usize::MAX],
                    next: 0,
                })
                .reconnect()
                .unwrap();
            }
            let mut c = restart(b.sd.path(), 7000);
            let why = format!("after {changes} changes, then {again:?}");
            let now = fs::read(at("replaced")).unwrap_or_else(|e| panic!("{why}: {e}"));
            let trash = trash_of(b.sd.path());
            let old_in_trash = trash.contains(&('R', "/replaced".into(), Some(b"old".into())));
            match &now[..] {
                // Nobody can tell after an interruption whether it is the new one.
                b"new" => left += u32::from(old_in_trash),
                b"old" => assert!(!replaced && !old_in_trash, "{why}"),
                _ => panic!("{why}: damaged"),
            }
            let in_trash = trash.contains(&('D', "/deleted".into(), None));
            assert_ne!(at("deleted").exists(), in_trash, "{why}");
            assert!(!deleted || in_trash, "{why}");
            assert!(!at("nxbridge/replacing").exists() && !at("nxbridge/incoming.tmp").exists(), "{why}");

            // Everything still works.
            let known = Known::read(&mut c, "/replaced", 0).unwrap();
            replace(&mut c, &b.source(b"third"), "/replaced", &known, 0)
                .unwrap_or_else(|e| panic!("{why}: {e}"));
            outcomes.insert((now, replaced, deleted));
        }
    }
    // Power was lost before, between, and after both changes, and while neither
    // version was in place.
    assert_eq!(outcomes.len(), 3, "{outcomes:?}");
    assert!(gaps > 0 && left > 0);
}

#[test]
fn a_restart_cleans_up() {
    let sd = TempDir::new().unwrap();
    let temp = sd.path().join("nxbridge/incoming.tmp");
    fs::create_dir(sd.path().join("nxbridge")).unwrap();
    fs::write(&temp, b"half a file").unwrap();
    let console = Console::start(sd.path(), 1).unwrap();
    let mut c = Client::new(Cutting { addr: console.addr, budgets: vec![usize::MAX], next: 0 });
    c.reconnect().unwrap();
    assert!(!temp.exists());
}

#[test]
fn changes_during_a_download_are_noticed() {
    let b = Bench::new();
    let file = b.sd.path().join("f");
    fs::write(&file, b"old").unwrap();
    let mut c = b.client();
    let meta = c.stat("/f").unwrap();
    let mut buf = [0; 8];
    assert_eq!(c.read_at("/f", meta.version, 0, &mut buf), Ok(3));
    assert_eq!(c.read_at("/f", meta.version, 3, &mut buf), Ok(0));
    assert_eq!(c.read_at("/f", meta.version, u64::MAX >> 1, &mut buf), Ok(0));
    fs::write(&file, b"new!").unwrap();
    assert_eq!(c.read_at("/f", meta.version, 0, &mut buf), Err(RemoteError::Changed));

    fs::remove_file(&file).unwrap();
    let result = download(&mut c, "/f", &b.pc.path().join("f"), Options::default());
    assert!(matches!(result, Err(DownloadError::Remote(RemoteError::NotFound))));
}

#[test]
fn malformed_requests_end_the_connection() {
    let b = Bench::new();
    let hello = [&[6, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0][..], b"NXBR\x01\x00"].concat();
    let ends = |bytes: &[&[u8]], replies: usize| {
        let mut s = TcpStream::connect(b.console.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&bytes.concat()).unwrap();
        let mut got = Vec::new();
        // The console may reset the connection, as it leaves data unread.
        if let Err(e) = s.read_to_end(&mut got) {
            assert_eq!(e.kind(), io::ErrorKind::ConnectionReset);
        }
        assert!(got.len() <= replies * 20, "{bytes:?}");
    };
    ends(&[&hello[..12], b"NXBX\x01\x00"], 0);
    ends(&[&hello[..12], b"NXBR\x02\x00"], 1);
    ends(&[&[0, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]], 0); // no greeting
    ends(&[&hello, &hello], 1);
    ends(&[&hello, &[0xFF, 0xFF, 0xFF, 0xFF, 2, 0, 0, 0, 2, 0, 0, 0]], 1); // too long
    ends(&[&hello, &[0, 0, 0, 0, 2, 0, 0, 0, 20, 0, 0, 0]], 1); // unknown kind
    ends(&[&hello, &[0, 0, 0, 0, 2, 0, 0, 0, 2, 1, 0, 0]], 1); // a reply
    ends(&[&hello, &[0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 1, 0]], 1); // reserved
    ends(&[&hello, &[7, 0, 0, 0, 2, 0, 0, 0, 8, 0, 0, 0], &[0; 7]], 1); // short
    b.client().ping().unwrap();
}

#[test]
fn many_parts_are_read_at_once() {
    const PART: usize = 64 * 1024;
    let b = Bench::new();
    let content: Vec<u8> = (0..PART * 6 + 5).map(|i| (i / 7) as u8).collect();
    fs::write(b.sd.path().join("f"), &content).unwrap();
    let mut c = b.client();
    let version = c.stat("/f").unwrap().version;
    for (offset, want) in [
        (0, 0),
        (0, 1),
        (3, PART),
        (0, PART * 5),
        (1, PART * 6),
        (0, PART * 9),
        (PART * 6, PART * 6),
        (PART * 8, 9),
    ] {
        let mut buf = vec![0; want];
        let n = c.read_range("/f", version, offset as u64, &mut buf).unwrap();
        let expected = &content[offset.min(content.len())..(offset + want).min(content.len())];
        assert!(buf[..n] == *expected, "{want} from {offset}");
    }
    // After an error the connection is still in step.
    let mut buf = vec![0; PART * 5];
    assert_eq!(c.read_range("/f", version + 1, 0, &mut buf), Err(RemoteError::Changed));
    assert_eq!(c.read_range("/none", version, 0, &mut buf), Err(RemoteError::NotFound));
    assert_eq!(c.stat("/f").unwrap().version, version);

    // The console serves one computer at a time.
    drop(c);

    // Wherever it is cut, what was read until then is right.
    let (mut partial, mut failed) = (0, 0);
    for cut in (38..PART * 5 + 2000).step_by(4999) {
        buf.fill(0);
        match b.cut_after(vec![cut, usize::MAX]).read_range("/f", version, 0, &mut buf) {
            Ok(n) => {
                assert!(n > 0 && buf[..n] == content[..n], "cut after {cut} bytes");
                partial += u32::from(n < buf.len());
            }
            Err(e) => {
                assert_eq!(e, RemoteError::Disconnected);
                failed += 1;
            }
        }
    }
    assert!(partial > 10 && failed > 5);
}

/// Loses the answer to every request while it is set, after it was carried out.
struct Deaf(SocketAddr, Rc<Cell<u32>>);
struct DeafStream(TcpStream, Rc<Cell<u32>>);

impl Connect for Deaf {
    type Stream = DeafStream;
    fn connect(&mut self) -> io::Result<DeafStream> {
        let stream = TcpStream::connect(self.0)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(DeafStream(stream, self.1.clone()))
    }
}

impl Read for DeafStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        match self.1.get() {
            0 => Ok(n),
            left => {
                self.1.set(left - 1);
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }
    }
}

impl Write for DeafStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Does something whose first answer is lost. Meanwhile others change something.
fn unheard<T>(
    b: &Bench,
    mut act: impl FnMut(&mut Client<Deaf>, u64) -> Result<T, RemoteError>,
    mut meanwhile: impl FnMut(),
) -> Result<T, RemoteError> {
    let lost = Rc::new(Cell::new(0));
    let mut c = Client::new(Deaf(b.console.addr, lost.clone()));
    c.reconnect().unwrap();
    let mut tries = 0;
    once(&mut c, 2, |c, ticket| {
        tries += 1;
        match tries {
            1 => lost.set(1),
            2 => meanwhile(),
            _ => {}
        }
        act(c, ticket)
    })
}

#[test]
fn a_lost_answer_never_hits_what_took_the_place() {
    let b = Bench::new();
    let at = |p: &str| b.sd.path().join(p);
    let write = |p: &str, data: &[u8]| fs::write(at(p), data).unwrap();
    // One connection at a time.
    let subject = |path: &str| b.client().subject(path);

    // Deleting, while someone makes another file at the path.
    write("f", b"first");
    let what = subject("/f");
    let id = unheard(&b, |c, t| c.trash(t, "/f", what), || write("f", b"other")).unwrap();
    assert_eq!(fs::read(at("f")).unwrap(), b"other");
    let items = trash_items(&mut b.client());
    assert_eq!((items.len(), items[0].id), (1, id));

    // Moving, with another file at the old path.
    let what = subject("/f");
    let moving = |c: &mut Client<Deaf>, t| c.rename(t, "/f", what, "/g", Move::ToFree);
    unheard(&b, moving, || write("f", b"third")).unwrap();
    assert_eq!((fs::read(at("f")).unwrap(), fs::read(at("g")).unwrap()), (b"third".into(), b"other".into()));

    // Creating a folder, which someone deletes again.
    unheard(&b, |c, t| c.create_dir(t, "/d"), || fs::remove_dir(at("d")).unwrap()).unwrap();
    assert!(!at("d").exists());

    // Restoring, and someone replaces the result.
    unheard(&b, |c, t| c.restore(t, id, "/h"), || write("h", b"not the item")).unwrap();
    assert_eq!(fs::read(at("h")).unwrap(), b"not the item");

    // The refusal is repeated as well, although it would work by now.
    write("i", b"in the way");
    let what = subject("/g");
    let moving = |c: &mut Client<Deaf>, t| c.rename(t, "/g", what, "/i", Move::ToFree);
    assert_eq!(unheard(&b, moving, || fs::remove_file(at("i")).unwrap()), Err(RemoteError::AlreadyExists));
    assert!(at("g").exists() && !at("i").exists());
}

#[test]
fn nothing_is_claimed_or_repeated_after_a_restart() {
    for is_done in [false, true] {
        let b = Bench::new();
        fs::write(b.sd.path().join("f"), b"f").unwrap();
        let mut c = b.client();
        let what = c.subject("/f");
        let ticket = c.ticket().unwrap();
        if is_done {
            c.trash(ticket, "/f", what).unwrap();
            fs::write(b.sd.path().join("f"), b"g").unwrap();
        }
        let mut c = restart(b.sd.path(), 7000);
        assert_eq!(c.trash(ticket, "/f", what), Err(RemoteError::Unknown));
        assert!(b.sd.path().join("f").exists());
        assert_eq!(trash_items(&mut c).len(), usize::from(is_done));
    }
    // So is a ticket that many others came after, or that was for something else.
    let b = Bench::new();
    let mut c = b.client();
    let ticket = c.ticket().unwrap();
    c.create_dir(ticket, "/a").unwrap();
    assert!(matches!(c.purge(ticket, 1), Err(RemoteError::Failed(_))));
    for _ in 0..8 {
        c.ticket().unwrap();
    }
    fs::remove_dir(b.sd.path().join("a")).unwrap();
    assert_eq!(c.create_dir(ticket, "/a"), Err(RemoteError::Unknown));
    assert!(!b.sd.path().join("a").exists());
}

#[test]
fn an_answer_that_never_comes_is_unknown() {
    let b = Bench::new();
    let lost = Rc::new(Cell::new(0));
    let mut c = Client::new(Deaf(b.console.addr, lost.clone()));
    c.reconnect().unwrap();
    let result = once(&mut c, 1, |c, ticket| {
        lost.set(u32::MAX);
        c.create_dir(ticket, "/a")
    });
    assert_eq!(result, Err(RemoteError::Unknown));
}

#[test]
fn only_the_version_that_was_seen_is_changed() {
    let b = Bench::new();
    let at = |p: &str| b.sd.path().join(p);
    let mut c = b.client();
    fs::write(at("f"), b"old").unwrap();
    fs::write(at("g"), b"target").unwrap();
    let (f, g) = (c.stat("/f").unwrap().version, c.stat("/g").unwrap().version);
    let mut go = |what, how| once(&mut c, 0, |c, t| c.rename(t, "/f", what, "/g", how));
    assert_eq!(go(Subject::File(f + 1), Move::Replacing(g)), Err(RemoteError::Changed));
    assert_eq!(go(Subject::File(f), Move::Replacing(g + 1)), Err(RemoteError::Changed));
    assert_eq!(go(Subject::Folder, Move::ToFree), Err(RemoteError::Changed));
    assert_eq!(go(Subject::File(f), Move::ToFree), Err(RemoteError::AlreadyExists));
    assert_eq!((fs::read(at("f")).unwrap(), fs::read(at("g")).unwrap()), (b"old".into(), b"target".into()));
    go(Subject::File(f), Move::Replacing(g)).unwrap();
    assert_eq!(fs::read(at("g")).unwrap(), b"old");
    for what in [Subject::File(f + 1), Subject::Folder] {
        assert_eq!(once(&mut c, 0, |c, t| c.trash(t, "/g", what)), Err(RemoteError::Changed));
    }
    // It is up to whoever moved it to compare it and delete the other.
    assert_eq!(trash_of(b.sd.path()), [('R', "/g".into(), Some(b"target".into()))]);
}

#[test]
fn moving_over_a_file_or_respelling_it_survives_losing_power() {
    let (mut seen, mut left) = (HashSet::new(), 0);
    for changes in 0..14 {
        for how in ["replace", "respell", "respell folder"] {
            let b = Bench::new();
            let at = |p: &str| b.sd.path().join(p);
            let mut c = b.client();
            fs::write(at("new"), b"new").unwrap();
            if how == "respell folder" {
                fs::create_dir(at("name")).unwrap();
                fs::write(at("name/f"), b"old").unwrap();
            } else {
                fs::write(at("name"), b"old").unwrap();
            }
            let (new, name) = (c.subject("/new"), c.subject("/name"));
            let Subject::File(version) = c.subject("/name") else {
                assert_eq!(how, "respell folder");
                b.console.knobs.changes.store(changes, Ordering::SeqCst);
                let done = once(&mut c, 0, |c, t| c.rename(t, "/name", name, "/NAME", Move::Respelling));
                let mut c = restart(b.sd.path(), 7000);
                let names = names(&mut c, "/");
                let is_new = names.contains("NAME");
                assert!(is_new || names.contains("name"), "{changes}: {names:?}");
                assert!(is_new || done.is_err());
                assert_eq!(fs::read(at("name/f")).unwrap(), b"old");
                assert_eq!(trash_items(&mut c), []);
                seen.insert((how, is_new));
                continue;
            };
            b.console.knobs.changes.store(changes, Ordering::SeqCst);
            let done = once(&mut c, 0, |c, t| match how {
                "replace" => c.rename(t, "/new", new, "/name", Move::Replacing(version)),
                _ => c.rename(t, "/name", name, "/NAME", Move::Respelling),
            });
            let mut c = restart(b.sd.path(), 7000);
            let (names, trash) = (names(&mut c, "/"), trash_of(b.sd.path()));
            let why = format!("{how} after {changes}: {done:?} {names:?} {trash:?}");
            let is_new = if how == "replace" { !names.contains("new") } else { names.contains("NAME") };
            assert!(is_new || done.is_err(), "{why}");
            let is_replaced = is_new && how == "replace";
            assert_eq!(fs::read(at("name")).unwrap(), if is_replaced { b"new" } else { b"old" }, "{why}");
            assert_eq!(names.len(), 2 - usize::from(is_replaced), "{why}");
            assert!(trash.is_empty() || is_replaced, "{why}");
            left += trash.len();
            seen.insert((how, is_new));
        }
    }
    assert_eq!(seen.len(), 6, "{seen:?}");
    assert!(left > 0);
}

#[test]
fn nothing_is_stored_before_everything_was_compared() {
    let b = Bench::new();
    let mut c = b.client();
    let file = b.sd.path().join("f");
    fs::write(&file, b"old").unwrap();
    let version = c.stat("/f").unwrap().version;
    let refused = |result| matches!(result, Err(RemoteError::Failed(why)) if why.contains("compared") || why.contains("checked"));

    // The console insists on it, whatever the computer does.
    let id = c.begin("/new", 3, 0).unwrap();
    c.append(id, 0, b"new").unwrap();
    c.check(id, 1, 2).unwrap();
    assert!(refused(c.commit(id)), "the first byte was left out");
    assert!(!b.sd.path().join("new").exists());
    let id = c.begin_replacing("/f", version, 3, 0).unwrap();
    c.append(id, 0, b"new").unwrap();
    assert!(refused(c.commit(id)));
    c.check(id, 1, 2).unwrap();
    assert!(refused(c.commit(id)), "the first byte was left out");
    c.check(id, 0, 3).unwrap();
    assert!(refused(c.commit(id)), "the old file was not compared");
    c.digest("/f", version, 1, 2).unwrap();
    assert!(refused(c.commit(id)));
    c.digest("/f", version, 0, 2).unwrap();
    c.digest("/f", version, 2, 1).unwrap();
    assert_eq!(c.commit(id).unwrap().meta, Some(c.stat("/f").unwrap()));
    assert_eq!(c.commit(id).unwrap().meta, Some(c.stat("/f").unwrap()));

    // So does the computer.
    let known = Known::read(&mut c, "/f", 0).unwrap();
    let mut sending = Sending::begin(&mut c, "/f", 1, 0, Some(known.clone()), 0).unwrap();
    assert!(matches!(sending.commit(&mut c), Err(UploadError::NotCompared)));
    sending.append(&mut c, b"x").unwrap();
    for _ in 0..2 {
        assert!(matches!(sending.commit(&mut c), Err(UploadError::NotCompared)));
        assert!(sending.prepare(&mut c).unwrap());
    }
    sending.commit(&mut c).unwrap();
    let unfinished = Known::nothing_of(c.stat("/f").unwrap());
    let result = Sending::begin(&mut c, "/f", 1, 0, Some(unfinished), 0);
    assert!(matches!(result, Err(UploadError::NotCompared)));
    assert_eq!(fs::read(&file).unwrap(), b"x");
}

#[test]
fn an_empty_file_that_grew_is_not_replaced() {
    let b = Bench::new();
    let mut c = b.client();
    let file = b.sd.path().join("f");
    fs::write(&file, b"").unwrap();
    let known = Known::read(&mut c, "/f", 0).unwrap();
    let mut sending = Sending::begin(&mut c, "/f", 0, 0, Some(known), 0).unwrap();
    assert!(!sending.prepare(&mut c).unwrap());
    fs::write(&file, b"now with content").unwrap();
    let result = sending.commit(&mut c);
    assert!(matches!(result, Err(UploadError::Remote(RemoteError::Changed))), "{result:?}");
    sending.abort(&mut c);
    assert_eq!(fs::read(&file).unwrap(), b"now with content");
    // An empty one that stayed empty is, also by another empty one.
    fs::write(&file, b"").unwrap();
    let known = Known::read(&mut c, "/f", 0).unwrap();
    replace(&mut c, &b.source(b""), "/f", &known, 0).unwrap();
    assert_eq!(trash_items(&mut c), []);
}

#[test]
fn a_trash_that_changes_while_it_is_listed_is_listed_again() {
    let b = Bench::new();
    let mut c = b.client();
    let name = "n".repeat(200);
    let paths: Vec<_> = (0..700).map(|i| format!("/{name}{i}")).collect();
    for path in &paths {
        fs::write(b.sd.path().join(&path[1..]), b"x").unwrap();
        c.trash_now(path).unwrap();
    }
    let first = c.trash_page(0).unwrap();
    let next = first.next.unwrap();
    assert_eq!(c.trash_page(next).unwrap().changes, first.changes);
    c.purge_now(first.items[0].id).unwrap();
    assert_ne!(c.trash_page(next).unwrap().changes, first.changes);
    assert_eq!(trash_items(&mut c).len(), 699);
}

#[test]
fn trash_that_cannot_be_read_does_not_seem_to_be_gone() {
    let b = Bench::new();
    let mut c = b.client();
    fs::write(b.sd.path().join("f"), b"f").unwrap();
    let id = c.trash_now("/f").unwrap();
    for name in ["item", "info"] {
        *b.console.knobs.unreadable.lock().unwrap() = Some(name);
        let items = trash_items(&mut c);
        assert_eq!((items.len(), items[0].id, items[0].is_unclear), (1, id, true), "{name}");
    }
    *b.console.knobs.unreadable.lock().unwrap() = None;
    assert!(!trash_items(&mut c)[0].is_unclear);
}

#[test]
fn a_part_that_is_left_is_told_from_the_whole() {
    let b = Bench::new();
    let mut c = b.client();
    let id = trash_tree(b.sd.path(), &mut c, "/d");
    // The item gets its other name, and then the first file cannot be deleted.
    b.console.knobs.changes.store(1, Ordering::SeqCst);
    assert_eq!(c.purge_now(id), Err(RemoteError::Partial));
    b.console.knobs.changes.store(u64::MAX, Ordering::SeqCst);
    assert!(trash_items(&mut c)[0].is_partial);
    assert_eq!(c.restore_now(id, "/d"), Err(RemoteError::Partial));
    c.purge_now(id).unwrap();
    assert_eq!(c.purge_now(id), Err(RemoteError::NotFound));
}
