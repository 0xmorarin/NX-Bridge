//! The computer's code against the console's code.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use console_sim::Console;
use nxbridge_core::{
    Client, Connect, DownloadError, Options, Remote, RemoteError, Store, UploadError, download, list, upload,
};
use tempfile::TempDir;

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
    for id in [0, 1] {
        assert_eq!(c.append(id, 0, b"x"), Err(RemoteError::NotFound));
        assert_eq!(c.commit(id), Err(RemoteError::NotFound));
        c.abort(id).unwrap();
    }
    assert_eq!(names(&mut c, "/"), HashSet::new());
    assert!(sd.path().join("nxbridge/incoming.tmp").exists());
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
    ends(&[&hello, &[0, 0, 0, 0, 2, 0, 0, 0, 13, 0, 0, 0]], 1); // unknown kind
    ends(&[&hello, &[0, 0, 0, 0, 2, 0, 0, 0, 2, 1, 0, 0]], 1); // a reply
    ends(&[&hello, &[0, 0, 0, 0, 2, 0, 0, 0, 2, 0, 1, 0]], 1); // reserved
    ends(&[&hello, &[7, 0, 0, 0, 2, 0, 0, 0, 8, 0, 0, 0], &[0; 7]], 1); // short
    b.client().ping().unwrap();
}
