//! Runs the console's protocol code, written in C, against a folder on this
//! computer. Only for tests.

mod saves;

use std::ffi::{CStr, c_char, c_int};
use std::fs::{self, File, ReadDir};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

pub use saves::{SimSave, SimSaves};

const TEMP_PATH: &str = "nxbridge/incoming.tmp";
const NAME_MAX: usize = 255 * 3;

/// Mirrors `NxbFsResult`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
enum FsResult {
    Ok,
    NotFound,
    AlreadyExists,
    NoSpace,
    #[allow(dead_code)]
    TooLarge,
    Failed,
}

impl From<io::Error> for FsResult {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Self::NotFound,
            io::ErrorKind::AlreadyExists => Self::AlreadyExists,
            io::ErrorKind::StorageFull => Self::NoSpace,
            _ => Self::Failed,
        }
    }
}

/// Mirrors `NxbFileInfo`.
#[repr(C)]
struct FileInfo {
    is_dir: bool,
    len: u64,
    version: u64,
    modified: u64,
}

/// Mirrors `NxbPlatform`.
#[repr(C)]
struct Platform {
    ctx: *mut Host,
    stat: unsafe extern "C" fn(&mut Host, *const c_char, &mut FileInfo) -> FsResult,
    volume: unsafe extern "C" fn(&mut Host, &mut u64, &mut u64) -> FsResult,
    read: unsafe extern "C" fn(&mut Host, *const c_char, u64, *mut u8, usize, &mut usize) -> FsResult,
    dir_open: unsafe extern "C" fn(&mut Host, *const c_char) -> FsResult,
    dir_next: unsafe extern "C" fn(&mut Host, *mut u8, &mut bool) -> FsResult,
    dir_close: unsafe extern "C" fn(&mut Host),
    temp_create: Option<unsafe extern "C" fn(&mut Host, u64) -> FsResult>,
    temp_write: Option<unsafe extern "C" fn(&mut Host, u64, *const u8, usize) -> FsResult>,
    temp_flush: Option<unsafe extern "C" fn(&mut Host) -> FsResult>,
    temp_read: Option<unsafe extern "C" fn(&mut Host, u64, *mut u8, usize) -> FsResult>,
    temp_commit: Option<unsafe extern "C" fn(&mut Host, *const c_char) -> FsResult>,
    temp_discard: Option<unsafe extern "C" fn(&mut Host)>,
    create_dir: Option<unsafe extern "C" fn(&mut Host, *const c_char) -> FsResult>,
    rename: Option<unsafe extern "C" fn(&mut Host, *const c_char, *const c_char) -> FsResult>,
    save: Option<unsafe extern "C" fn(&mut Host, *const c_char, *const u8, usize) -> FsResult>,
    remove: Option<unsafe extern "C" fn(&mut Host, *const c_char) -> FsResult>,
    remove_tree: Option<unsafe extern "C" fn(&mut Host, *const c_char) -> FsResult>,
    hash_begin: unsafe extern "C" fn(&mut Host),
    hash_update: unsafe extern "C" fn(&mut Host, *const u8, usize),
    hash_end: unsafe extern "C" fn(&mut Host, &mut [u8; 32]),
}

/// Mirrors `NxbStream`.
#[repr(C)]
struct Stream {
    ctx: *mut TcpStream,
    recv: unsafe extern "C" fn(&mut TcpStream, *mut u8, usize) -> bool,
    send: unsafe extern "C" fn(&mut TcpStream, *const u8, usize) -> bool,
}

impl Default for Stream {
    fn default() -> Self {
        Self { ctx: null_mut(), recv, send }
    }
}

/// Mirrors `NxbSocket`.
#[repr(C)]
struct Socket {
    ctx: *mut TcpStream,
    recv: unsafe extern "C" fn(&mut TcpStream, *mut u8, usize) -> c_int,
    send: unsafe extern "C" fn(&mut TcpStream, *const u8, usize) -> c_int,
}

#[repr(C)]
struct Server {
    _opaque: [u8; 0],
}

#[repr(C)]
struct Tls {
    _opaque: [u8; 0],
}

// The code in C only passes these pointers on.
#[allow(improper_ctypes)]
unsafe extern "C" {
    fn sim_server_new(
        platform: *const Platform,
        first_id: u64,
        saves: *const saves::Backend,
        restore: *const saves::Backend,
        changes: *const saves::Changes,
    ) -> *mut Server;
    fn sim_tls_new(
        cert: *const u8,
        cert_len: usize,
        key: *const u8,
        key_len: usize,
        peers: *const [u8; 32],
        peer_count: usize,
    ) -> *mut Tls;
    fn nxb_tls_accept(tls: *mut Tls, socket: *const Socket, out: *mut Stream) -> bool;
    fn nxb_tls_close(tls: *mut Tls);
    fn nxb_server_run(server: *mut Server, stream: *const Stream);
}

/// Gets whether it was moved already, from where and to where.
type OnMove = Box<dyn FnMut(bool, &Path, &Path) + Send>;

/// Things tests can change while the console runs.
pub struct Knobs {
    pub free: AtomicU64,
    /// Damage the next data that is written.
    pub decay: AtomicBool,
    /// Changes to the storage that still work. All later ones fail, as if the
    /// power had been cut.
    pub changes: AtomicU64,
    /// The storage does not tell anything about what has this name in the trash.
    pub unreadable: Mutex<Option<&'static str>>,
    /// Runs right before and after something is moved, as a program on the
    /// console could.
    pub on_move: Mutex<Option<OnMove>>,
}

struct Host {
    root: PathBuf,
    knobs: Arc<Knobs>,
    dir: Option<ReadDir>,
    temp: Option<File>,
    hash: Sha256,
}

impl Host {
    unsafe fn path(&self, path: *const c_char) -> PathBuf {
        let path = unsafe { CStr::from_ptr(path) }.to_str().expect("paths are checked before use");
        self.root.join(path.strip_prefix('/').expect("paths are checked before use"))
    }

    /// Uses up one change to the storage.
    fn change(&self) -> io::Result<()> {
        match self.knobs.changes.load(Ordering::SeqCst) {
            0 => return Err(io::Error::other("no power")),
            u64::MAX => {}
            n => self.knobs.changes.store(n - 1, Ordering::SeqCst),
        }
        Ok(())
    }

    /// Moves something, to where nothing is.
    fn move_to(&self, from: &Path, to: &Path) -> io::Result<()> {
        let tell = |is_done| {
            if let Some(hook) = self.knobs.on_move.lock().unwrap().as_mut() {
                hook(is_done, from, to);
            }
        };
        self.change()?;
        tell(false);
        fs::rename(from, to)?;
        tell(true);
        Ok(())
    }

    fn temp_path(&self) -> PathBuf {
        self.root.join(TEMP_PATH)
    }
}

fn answer(result: io::Result<()>) -> FsResult {
    match result {
        Ok(()) => FsResult::Ok,
        Err(e) => e.into(),
    }
}

fn info_of(path: &Path) -> io::Result<FileInfo> {
    let meta = fs::metadata(path)?;
    if meta.is_dir() {
        return Ok(FileInfo { is_dir: true, len: 0, version: 0, modified: 0 });
    }
    let time = meta.modified()?.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    // As coarse as on the console, where times are kept in steps of 2 seconds.
    let version = (time.as_secs() / 2).wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(meta.len());
    Ok(FileInfo { is_dir: false, len: meta.len(), version, modified: time.as_secs() })
}

unsafe extern "C" fn stat(host: &mut Host, path: *const c_char, out: &mut FileInfo) -> FsResult {
    let path = unsafe { host.path(path) };
    let unreadable = *host.knobs.unreadable.lock().unwrap();
    if unreadable.is_some_and(|name| path.ends_with(name))
        && path.starts_with(host.root.join("nxbridge/trash"))
    {
        return FsResult::Failed;
    }
    answer(info_of(&path).map(|info| *out = info))
}

unsafe extern "C" fn volume(host: &mut Host, total: &mut u64, free: &mut u64) -> FsResult {
    *total = 64 << 30;
    *free = host.knobs.free.load(Ordering::SeqCst);
    FsResult::Ok
}

/// Fills `buf` as far as the file goes.
fn read_full(file: &mut File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    if offset >= file.metadata()?.len() {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut done = 0;
    while done < buf.len() {
        match file.read(&mut buf[done..])? {
            0 => break,
            n => done += n,
        }
    }
    Ok(done)
}

unsafe extern "C" fn read(
    host: &mut Host,
    path: *const c_char,
    offset: u64,
    buf: *mut u8,
    len: usize,
    got: &mut usize,
) -> FsResult {
    let buf = unsafe { std::slice::from_raw_parts_mut(buf, len) };
    let path = unsafe { host.path(path) };
    answer(File::open(path).and_then(|mut f| read_full(&mut f, offset, buf)).map(|n| *got = n))
}

unsafe extern "C" fn dir_open(host: &mut Host, path: *const c_char) -> FsResult {
    assert!(host.dir.is_none(), "one folder at a time");
    answer(fs::read_dir(unsafe { host.path(path) }).map(|d| host.dir = Some(d)))
}

unsafe extern "C" fn dir_next(host: &mut Host, name: *mut u8, is_dir: &mut bool) -> FsResult {
    let entry = match host.dir.as_mut().expect("the folder is open").next() {
        None => return FsResult::NotFound,
        Some(Err(e)) => return e.into(),
        Some(Ok(entry)) => entry,
    };
    let text = entry.file_name().into_string().unwrap();
    assert!(text.len() <= NAME_MAX);
    *is_dir = entry.path().is_dir();
    unsafe {
        name.copy_from_nonoverlapping(text.as_ptr(), text.len());
        name.add(text.len()).write(0);
    }
    FsResult::Ok
}

unsafe extern "C" fn dir_close(host: &mut Host) {
    host.dir.take().expect("the folder is open");
}

unsafe extern "C" fn temp_create(host: &mut Host, len: u64) -> FsResult {
    host.temp = None;
    if len > host.knobs.free.load(Ordering::SeqCst) {
        return FsResult::NoSpace;
    }
    let path = host.temp_path();
    let file = host
        .change()
        .and_then(|()| fs::create_dir_all(path.parent().unwrap()))
        .and_then(|()| File::options().read(true).write(true).create(true).truncate(true).open(path))
        .and_then(|f| f.set_len(len).map(|()| f));
    answer(file.map(|f| host.temp = Some(f)))
}

unsafe extern "C" fn temp_write(host: &mut Host, offset: u64, data: *const u8, len: usize) -> FsResult {
    let mut data = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    if host.knobs.decay.swap(false, Ordering::SeqCst) {
        data[0] ^= 1;
    }
    let file = host.temp.as_mut().expect("a file is being received");
    answer(file.seek(SeekFrom::Start(offset)).and_then(|_| file.write_all(&data)))
}

unsafe extern "C" fn temp_flush(host: &mut Host) -> FsResult {
    // Waiting for the disk would only slow the tests down.
    answer(host.temp.as_mut().expect("a file is being received").flush())
}

unsafe extern "C" fn temp_read(host: &mut Host, offset: u64, buf: *mut u8, len: usize) -> FsResult {
    let buf = unsafe { std::slice::from_raw_parts_mut(buf, len) };
    let file = host.temp.as_mut().expect("a file is being received");
    match read_full(file, offset, buf) {
        Ok(n) if n == len => FsResult::Ok,
        Ok(_) => FsResult::Failed,
        Err(e) => e.into(),
    }
}

unsafe extern "C" fn temp_commit(host: &mut Host, path: *const c_char) -> FsResult {
    let path = unsafe { host.path(path) };
    // Unlike on the console, renaming here would replace a file.
    if path.exists() {
        return FsResult::AlreadyExists;
    }
    host.temp = None;
    match host.move_to(&host.temp_path(), &path) {
        Ok(()) => FsResult::Ok,
        Err(e) => {
            host.temp = File::options().read(true).write(true).open(host.temp_path()).ok();
            e.into()
        }
    }
}

unsafe extern "C" fn temp_discard(host: &mut Host) {
    host.temp = None;
    let _ = host.change().and_then(|()| fs::remove_file(host.temp_path()));
}

unsafe extern "C" fn create_dir(host: &mut Host, path: *const c_char) -> FsResult {
    let path = unsafe { host.path(path) };
    // Trying again does not use up a change.
    if path.exists() {
        return FsResult::AlreadyExists;
    }
    answer(host.change().and_then(|()| fs::create_dir(path)))
}

unsafe extern "C" fn rename(host: &mut Host, from: *const c_char, to: *const c_char) -> FsResult {
    let (from, to) = unsafe { (host.path(from), host.path(to)) };
    if to.exists() {
        return FsResult::AlreadyExists;
    }
    answer(host.move_to(&from, &to))
}

unsafe extern "C" fn save(host: &mut Host, path: *const c_char, data: *const u8, len: usize) -> FsResult {
    let path = unsafe { host.path(path) };
    let data = unsafe { std::slice::from_raw_parts(data, len) };
    // The file and its content are stored one after the other.
    let result = host
        .change()
        .and_then(|()| fs::write(&path, b""))
        .and_then(|()| host.change())
        .and_then(|()| fs::write(&path, data));
    answer(result)
}

/// Deletes one thing at a time, so that power can fail in the middle.
fn delete_tree(host: &Host, path: &Path) -> io::Result<()> {
    if !path.is_dir() {
        host.change()?;
        return fs::remove_file(path);
    }
    for entry in fs::read_dir(path)? {
        delete_tree(host, &entry?.path())?;
    }
    host.change()?;
    fs::remove_dir(path)
}

unsafe extern "C" fn remove_tree(host: &mut Host, path: *const c_char) -> FsResult {
    let path = unsafe { host.path(path) };
    if !path.exists() {
        return FsResult::NotFound;
    }
    answer(delete_tree(host, &path))
}

unsafe extern "C" fn remove(host: &mut Host, path: *const c_char) -> FsResult {
    let path = unsafe { host.path(path) };
    if !path.exists() {
        return FsResult::NotFound;
    }
    let result = host.change();
    answer(result.and_then(|()| if path.is_dir() { fs::remove_dir(path) } else { fs::remove_file(path) }))
}

unsafe extern "C" fn hash_begin(host: &mut Host) {
    host.hash.reset();
}

unsafe extern "C" fn hash_update(host: &mut Host, data: *const u8, len: usize) {
    host.hash.update(unsafe { std::slice::from_raw_parts(data, len) });
}

unsafe extern "C" fn hash_end(host: &mut Host, out: &mut [u8; 32]) {
    *out = host.hash.finalize_reset().into();
}

unsafe extern "C" fn recv(stream: &mut TcpStream, buf: *mut u8, len: usize) -> bool {
    stream.read_exact(unsafe { std::slice::from_raw_parts_mut(buf, len) }).is_ok()
}

unsafe extern "C" fn send(stream: &mut TcpStream, buf: *const u8, len: usize) -> bool {
    stream.write_all(unsafe { std::slice::from_raw_parts(buf, len) }).is_ok()
}

unsafe extern "C" fn socket_recv(stream: &mut TcpStream, buf: *mut u8, len: usize) -> c_int {
    let buf = unsafe { std::slice::from_raw_parts_mut(buf, len) };
    stream.read(buf).map_or(-1, |n| n as c_int)
}

unsafe extern "C" fn socket_send(stream: &mut TcpStream, buf: *const u8, len: usize) -> c_int {
    stream.write(unsafe { std::slice::from_raw_parts(buf, len) }).map_or(-1, |n| n as c_int)
}

/// What the console needs to know for encrypted connections.
pub struct Pairing {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
    /// Fingerprints of the computers that may connect.
    pub peers: Vec<[u8; 32]>,
}

/// A console whose SD card is a folder on this computer. It keeps running
/// until the process ends.
pub struct Console {
    pub addr: SocketAddr,
    pub knobs: Arc<Knobs>,
}

impl Console {
    /// Accepts anyone, without encryption.
    pub fn start(root: &Path, first_id: u64) -> io::Result<Self> {
        Self::run(root, first_id, None, true, u64::MAX, None)
    }

    /// Like `start`, but stores nothing.
    pub fn start_read_only(root: &Path) -> io::Result<Self> {
        Self::run(root, 1, None, false, u64::MAX, None)
    }

    /// Like `start_read_only`, but also offers saves, only to paired computers if
    /// there is a pairing.
    pub fn start_with_saves(
        root: &Path,
        pairing: Option<Pairing>,
        saves: Arc<Mutex<SimSaves>>,
    ) -> io::Result<Self> {
        Self::run(root, 1, pairing, false, u64::MAX, Some(saves))
    }

    /// Like `start`, but the power fails after a number of changes to the
    /// storage.
    pub fn start_with(root: &Path, first_id: u64, changes: u64) -> io::Result<Self> {
        Self::run(root, first_id, None, true, changes, None)
    }

    /// Accepts only paired computers.
    pub fn start_paired(root: &Path, first_id: u64, pairing: Pairing) -> io::Result<Self> {
        Self::run(root, first_id, Some(pairing), true, u64::MAX, None)
    }

    fn run(
        root: &Path,
        first_id: u64,
        pairing: Option<Pairing>,
        writable: bool,
        changes: u64,
        saves: Option<Arc<Mutex<SimSaves>>>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let knobs = Arc::new(Knobs {
            free: AtomicU64::new(32 << 30),
            decay: AtomicBool::new(false),
            changes: AtomicU64::new(changes),
            unreadable: Mutex::new(None),
            on_move: Mutex::new(None),
        });
        let host =
            Host { root: root.into(), knobs: knobs.clone(), dir: None, temp: None, hash: Sha256::new() };
        let (started, is_started) = mpsc::channel();
        thread::spawn(move || serve(&listener, host, first_id, pairing.as_ref(), writable, saves, &started));
        // What it does to the storage at the start must not meet what the caller
        // does next, or another console that is started with the same storage.
        is_started.recv().map_err(io::Error::other)?;
        Ok(Self { addr, knobs })
    }
}

fn serve(
    listener: &TcpListener,
    mut host: Host,
    first_id: u64,
    pairing: Option<&Pairing>,
    writable: bool,
    saves: Option<Arc<Mutex<SimSaves>>>,
    started: &mpsc::Sender<()>,
) {
    let platform = Platform {
        ctx: &raw mut host,
        stat,
        volume,
        read,
        dir_open,
        dir_next,
        dir_close,
        temp_create: writable.then_some(temp_create),
        temp_write: writable.then_some(temp_write),
        temp_flush: writable.then_some(temp_flush),
        temp_read: writable.then_some(temp_read),
        temp_commit: writable.then_some(temp_commit),
        temp_discard: writable.then_some(temp_discard),
        create_dir: writable.then_some(create_dir),
        rename: writable.then_some(rename),
        save: writable.then_some(save),
        remove: writable.then_some(remove),
        remove_tree: writable.then_some(remove_tree),
        hash_begin,
        hash_update,
        hash_end,
    };
    // One for each of the two modules.
    let mut hosts = saves.map(|s| (saves::Host::new(s.clone(), false), saves::Host::new(s, true)));
    let backends = hosts.as_mut().map(|(r, w)| (saves::backend(r), saves::backend(w), saves::changes(w)));
    let (reader, writer, changes) = backends
        .as_ref()
        .map_or((null(), null(), null()), |(r, w, c)| (&raw const *r, &raw const *w, &raw const *c));
    let server = unsafe { sim_server_new(&platform, first_id, reader, writer, changes) };
    assert!(!server.is_null());
    let tls = pairing.map(|p| unsafe {
        let (cert, key, peers) = (&p.cert, &p.key, &p.peers);
        sim_tls_new(cert.as_ptr(), cert.len(), key.as_ptr(), key.len(), peers.as_ptr(), peers.len())
    });
    assert!(tls.is_none_or(|t| !t.is_null()), "the identity is not usable");
    let _ = started.send(());
    for mut tcp in listener.incoming().flatten() {
        let _ = tcp.set_nodelay(true);
        let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
        let Some(tls) = tls else {
            let stream = Stream { ctx: &raw mut tcp, ..Default::default() };
            unsafe { nxb_server_run(server, &stream) };
            continue;
        };
        let socket = Socket { ctx: &raw mut tcp, recv: socket_recv, send: socket_send };
        let mut stream = Stream::default();
        unsafe {
            if nxb_tls_accept(tls, &socket, &mut stream) {
                nxb_server_run(server, &stream);
            }
            nxb_tls_close(tls);
        }
    }
}
