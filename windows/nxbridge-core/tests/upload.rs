//! Uploads to a stand-in console over real TCP connections.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use nxbridge_core::frame::{Frame, Kind, MAGIC, VERSION, read_frame, write_frame};
use nxbridge_core::{Client, Connect, RemoteError, Report, UploadError, upload};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

const OK: u16 = 0;
const NOT_FOUND: u16 = 1;
const ALREADY_EXISTS: u16 = 3;
const NO_SPACE: u16 = 4;
const CORRUPT: u16 = 5;

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// Lose the connection before the request is carried out.
    Before,
    /// Carry it out, but lose the reply.
    After,
    /// Damage the request on its way.
    Damage,
}

struct Pending {
    path: String,
    len: u64,
    modified: u64,
    data: Vec<u8>,
}

#[derive(Default)]
struct State {
    files: HashMap<String, (Vec<u8>, u64)>,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    space: u64,
    log: Vec<Kind>,
    /// Decides what goes wrong with the n-th request of a kind, from 0.
    fault: Option<fn(Kind, usize) -> Option<Fault>>,
    /// Flip a bit of the stored data before it is read back.
    decay: bool,
    /// Another program creates the file just before the commit.
    rival: bool,
    /// The stored file has the right length, but its last bit is wrong.
    impostor: bool,
}

type Shared = Arc<Mutex<State>>;

impl State {
    fn handle(&mut self, req: &Frame) -> (u16, Vec<u8>) {
        let p = &req.payload;
        let int = |at: usize| u64::from_le_bytes(p[at..at + 8].try_into().unwrap());
        let text = |at: usize| String::from_utf8(p[at..].to_vec()).unwrap();
        match req.kind {
            Kind::Hello => (OK, [&MAGIC[..], &VERSION.to_le_bytes()].concat()),
            Kind::Stat => match self.files.get(&text(0)) {
                Some((data, modified)) => {
                    (OK, [data.len() as u64, 1, *modified].map(u64::to_le_bytes).concat())
                }
                None => (NOT_FOUND, vec![]),
            },
            Kind::Read => {
                let Some((data, _)) = self.files.get(&text(20)) else { return (NOT_FOUND, vec![]) };
                let start = data.len().min(int(8) as usize);
                let len = u32::from_le_bytes(p[16..20].try_into().unwrap()) as usize;
                let part = &data[start..data.len().min(start + len)];
                (OK, [&Sha256::digest(part)[..], part].concat())
            }
            Kind::Digest => {
                let Some((data, _)) = self.files.get(&text(20)) else { return (NOT_FOUND, vec![]) };
                let start = int(8) as usize;
                let len = u32::from_le_bytes(p[16..20].try_into().unwrap()) as usize;
                (OK, Sha256::digest(&data[start..start + len]).to_vec())
            }
            Kind::Begin => {
                let (len, modified, path) = (int(0), int(8), text(16));
                if self.files.contains_key(&path) {
                    return (ALREADY_EXISTS, vec![]);
                }
                if len > self.space {
                    return (NO_SPACE, vec![]);
                }
                self.next_id += 1;
                self.pending.insert(self.next_id, Pending { path, len, modified, data: vec![] });
                (OK, self.next_id.to_le_bytes().into())
            }
            _ if !self.pending.contains_key(&int(0)) => (NOT_FOUND, vec![]),
            Kind::Stored => (OK, (self.pending[&int(0)].data.len() as u64).to_le_bytes().into()),
            Kind::Append => {
                let (offset, data) = (int(8), &p[48..]);
                let file = self.pending.get_mut(&int(0)).unwrap();
                assert_eq!(offset, file.data.len() as u64, "data sent twice or left out");
                if Sha256::digest(data)[..] != p[16..48] {
                    return (CORRUPT, vec![]);
                }
                file.data.extend(data);
                (OK, vec![])
            }
            Kind::Check => {
                let start = int(8) as usize;
                let len = u32::from_le_bytes(p[16..20].try_into().unwrap()) as usize;
                let data = &mut self.pending.get_mut(&int(0)).unwrap().data;
                if std::mem::take(&mut self.decay) {
                    *data.last_mut().unwrap() ^= 1;
                }
                (OK, Sha256::digest(&data[start..start + len]).to_vec())
            }
            Kind::Commit => {
                let id = int(0);
                let path = self.pending[&id].path.clone();
                if self.rival {
                    self.files.insert(path.clone(), (b"rival".to_vec(), 1));
                }
                if self.files.contains_key(&path) {
                    return (ALREADY_EXISTS, vec![]);
                }
                let mut done = self.pending.remove(&id).unwrap();
                assert_eq!(done.data.len() as u64, done.len);
                if self.impostor {
                    *done.data.last_mut().unwrap() ^= 1;
                }
                let words = [0, done.data.len() as u64, 1, done.modified];
                self.files.insert(path, (done.data, done.modified));
                (OK, words.map(u64::to_le_bytes).concat())
            }
            Kind::Abort => {
                self.pending.remove(&int(0));
                (OK, vec![])
            }
            _ => unreachable!(),
        }
    }
}

fn serve(mut s: TcpStream, state: &Shared) -> io::Result<()> {
    loop {
        let mut req = read_frame(&mut s)?;
        let mut state = state.lock().unwrap();
        let n = state.log.iter().filter(|k| **k == req.kind).count();
        state.log.push(req.kind);
        let fault = state.fault.and_then(|f| f(req.kind, n));
        match fault {
            Some(Fault::Before) => return s.shutdown(Shutdown::Both),
            Some(Fault::Damage) => *req.payload.last_mut().unwrap() ^= 1,
            _ => {}
        }
        let (status, body) = state.handle(&req);
        drop(state);
        if fault == Some(Fault::After) {
            return s.shutdown(Shutdown::Both);
        }
        let mut out = Vec::new();
        let payload = [&status.to_le_bytes()[..], &body].concat();
        write_frame(&mut out, &Frame { id: req.id, kind: req.kind, reply: true, payload })?;
        s.write_all(&out)?;
    }
}

struct Tcp(SocketAddr);

impl Connect for Tcp {
    type Stream = TcpStream;
    fn connect(&mut self) -> io::Result<TcpStream> {
        let s = TcpStream::connect(self.0)?;
        s.set_read_timeout(Some(Duration::from_secs(60)))?;
        s.set_write_timeout(Some(Duration::from_secs(60)))?;
        s.set_nodelay(true)?;
        Ok(s)
    }
}

const PATH: &str = "/dir/ファイル.bin";

struct Bench {
    state: Shared,
    client: Client<Tcp>,
    dir: TempDir,
}

impl Bench {
    fn new() -> Self {
        let state = Shared::default();
        state.lock().unwrap().space = u64::MAX;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = state.clone();
        thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let _ = serve(s, &shared);
            }
        });
        Self { state, client: Client::new(Tcp(addr)), dir: TempDir::new().unwrap() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn upload(&mut self, data: &[u8]) -> Result<Report, UploadError> {
        let source = self.dir.path().join("source");
        fs::write(&source, data).unwrap();
        upload(&mut self.client, &source, PATH, 2)
    }

    /// Uploads, and checks that the console ends up with exactly this file.
    fn succeeds(&mut self, data: &[u8]) {
        let report = self.upload(data).unwrap();
        assert_eq!((report.len, &report.sha256[..]), (data.len() as u64, &Sha256::digest(data)[..]));
        let source = fs::metadata(self.dir.path().join("source")).unwrap().modified().unwrap();
        let state = self.state();
        let (stored, modified) = &state.files[PATH];
        assert!(stored == data);
        assert_eq!(*modified, source.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs());
        assert_eq!(state.files.len(), 1);
    }
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

const MIB: usize = 1024 * 1024;

#[test]
fn a_lost_commit_is_confirmed_by_content() {
    let lose_reply = |kind, n| (kind == Kind::Commit && n == 0).then_some(Fault::After);
    for len in [1, 3 * MIB + 5] {
        let mut b = Bench::new();
        b.state().fault = Some(lose_reply);
        b.succeeds(&sample(len));

        let mut b = Bench::new();
        b.state().fault = Some(lose_reply);
        b.state().impostor = true;
        let result = b.upload(&sample(len));
        assert!(matches!(result, Err(UploadError::Remote(RemoteError::Unknown))), "{result:?}");
    }
}

#[test]
fn stores_files_of_boundary_sizes() {
    for len in [0, 1, 65_535, 65_536, 65_537, MIB - 1, MIB, MIB + 1, 3 * MIB + 7] {
        let mut b = Bench::new();
        b.succeeds(&sample(len));
        assert!(b.state().pending.is_empty());
    }
}

#[test]
fn survives_disconnects_at_every_step() {
    for fault in [Fault::Before, Fault::After] {
        for kind in [Kind::Begin, Kind::Append, Kind::Stored, Kind::Check, Kind::Commit] {
            let mut b = Bench::new();
            // One plain function per case, as the console is shared by threads.
            b.state().fault = Some(match (fault, kind) {
                (Fault::Before, Kind::Begin) => |k, n| (k == Kind::Begin && n == 0).then_some(Fault::Before),
                (Fault::Before, Kind::Append) => {
                    |k, n| (k == Kind::Append && n % 3 == 1).then_some(Fault::Before)
                }
                (Fault::Before, Kind::Stored) => |k, n| match k {
                    Kind::Append if n == 1 => Some(Fault::Before),
                    Kind::Stored if n == 0 => Some(Fault::Before),
                    _ => None,
                },
                (Fault::Before, Kind::Check) => |k, n| (k == Kind::Check && n == 1).then_some(Fault::Before),
                (Fault::Before, _) => |k, n| (k == Kind::Commit && n == 0).then_some(Fault::Before),
                (_, Kind::Begin) => |k, n| (k == Kind::Begin && n == 0).then_some(Fault::After),
                (_, Kind::Append) => |k, n| (k == Kind::Append && n % 3 == 1).then_some(Fault::After),
                (_, Kind::Stored) => |k, n| match k {
                    Kind::Append if n == 1 => Some(Fault::After),
                    Kind::Stored if n == 0 => Some(Fault::After),
                    _ => None,
                },
                (_, Kind::Check) => |k, n| (k == Kind::Check && n == 1).then_some(Fault::After),
                (_, _) => |k, n| (k == Kind::Commit && n == 0).then_some(Fault::After),
            });
            b.succeeds(&sample(MIB + 100_000));
        }
    }
}

#[test]
fn sends_damaged_data_again() {
    let mut b = Bench::new();
    b.state().fault = Some(|k, n| (k == Kind::Append && n % 4 == 1).then_some(Fault::Damage));
    b.succeeds(&sample(MIB));
}

#[test]
fn gives_up_without_leaving_a_file() {
    let mut b = Bench::new();
    b.state().fault = Some(|k, n| (k == Kind::Append && n > 2).then_some(Fault::Damage));
    assert!(matches!(b.upload(&sample(MIB)), Err(UploadError::Remote(RemoteError::Corrupt))));
    assert!(b.state().files.is_empty() && b.state().pending.is_empty());

    let mut b = Bench::new();
    b.state().fault = Some(|k, n| (k == Kind::Append && n > 2).then_some(Fault::Before));
    assert!(matches!(b.upload(&sample(MIB)), Err(UploadError::Remote(RemoteError::Disconnected))));
    assert!(b.state().files.is_empty());
}

#[test]
fn notices_data_that_decays_on_the_console() {
    let mut b = Bench::new();
    b.state().decay = true;
    assert!(matches!(b.upload(&sample(MIB)), Err(UploadError::Corrupt)));
    assert!(b.state().files.is_empty() && b.state().pending.is_empty());
}

#[test]
fn never_replaces_a_file() {
    let mut b = Bench::new();
    b.state().files.insert(PATH.into(), (b"keep me".to_vec(), 1));
    assert!(matches!(b.upload(b"new"), Err(UploadError::DestinationExists)));
    assert_eq!(b.state().files[PATH].0, b"keep me");

    let mut b = Bench::new();
    b.state().rival = true;
    assert!(matches!(b.upload(b"new"), Err(UploadError::DestinationExists)));
    assert_eq!(b.state().files[PATH].0, b"rival");
    assert!(b.state().pending.is_empty());
}

#[test]
fn does_not_take_a_rival_file_for_its_own() {
    // The commit never arrives, and another file appears at the path.
    let mut b = Bench::new();
    b.state().rival = true;
    b.state().fault = Some(|k, n| (k == Kind::Commit && n == 0).then_some(Fault::Before));
    assert!(matches!(b.upload(b"12345"), Err(UploadError::DestinationExists)));
    assert_eq!(b.state().files[PATH].0, b"rival");
}

#[test]
fn reports_a_full_console_before_sending() {
    let mut b = Bench::new();
    b.state().space = 10;
    assert!(matches!(b.upload(&sample(11)), Err(UploadError::Remote(RemoteError::NoSpace))));
    assert!(!b.state().log.contains(&Kind::Append));
}

#[cfg(windows)]
#[test]
fn a_file_being_written_is_not_uploaded() {
    let mut b = Bench::new();
    let source = b.dir.path().join("source");
    let _writer = fs::File::create(&source).unwrap();
    let result = upload(&mut b.client, &source, PATH, 2);
    assert!(matches!(result, Err(UploadError::Local(_))));
    assert!(b.state().log.is_empty());
}
