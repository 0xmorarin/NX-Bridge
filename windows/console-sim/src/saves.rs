//! The saves of the console, each a folder on this computer.

use std::ffi::{CStr, c_char};
use std::fs::{self, File};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::read_full;

const PATH_MAX: usize = 0x300;

/// Mirrors `NxbSavesResult`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
enum SavesResult {
    Ok,
    NotFound,
    #[allow(dead_code)]
    Busy,
    #[allow(dead_code)]
    Unknown,
    #[allow(dead_code)]
    Closed,
    #[allow(dead_code)]
    Refused,
    Failed,
}

/// Mirrors `NxbSaveId`.
#[repr(C)]
struct SaveId {
    title: u64,
    user: [u8; 16],
    index: u16,
    kind: u8,
    zero: [u8; 5],
}

/// Mirrors `NxbSaveEntry`.
#[repr(C)]
struct SaveEntry {
    name: [u8; PATH_MAX + 1],
    is_dir: bool,
    len: u64,
}

/// Mirrors `NxbSavesBackend`.
#[repr(C)]
pub(crate) struct Backend {
    ctx: *mut Host,
    now_ms: unsafe extern "C" fn(&mut Host) -> u64,
    environment: unsafe extern "C" fn(&mut Host) -> u32,
    running: unsafe extern "C" fn(&mut Host, u64) -> u32,
    save_at: unsafe extern "C" fn(&mut Host, u32, &mut SaveId, &mut u64) -> SavesResult,
    open: unsafe extern "C" fn(&mut Host, &SaveId) -> SavesResult,
    close: unsafe extern "C" fn(&mut Host),
    revision: unsafe extern "C" fn(&mut Host, &mut u64) -> SavesResult,
    entry_at: unsafe extern "C" fn(&mut Host, *const c_char, u32, &mut SaveEntry) -> SavesResult,
    entries_end: unsafe extern "C" fn(&mut Host),
    read: unsafe extern "C" fn(&mut Host, *const c_char, u64, *mut u8, usize, &mut usize) -> SavesResult,
}

/// A save on the simulated console.
#[derive(Clone, Debug)]
pub struct SimSave {
    pub title: u64,
    pub user: u128,
    /// As in `NxbSaveKind`, or anything else for one that must not be offered.
    pub kind: u8,
    pub index: u16,
    pub folder: PathBuf,
    /// Changes whenever the title stores something.
    pub revision: u64,
}

type Hook = Box<dyn FnMut(u64, &mut SimSaves) + Send>;

/// What tests can change while the console runs.
#[derive(Default)]
pub struct SimSaves {
    pub saves: Vec<SimSave>,
    /// Titles that are running or suspended.
    pub running: Vec<u64>,
    /// Whether the console fails to find out what is running.
    pub is_blind: bool,
    pub is_emummc: bool,
    pub emummc_id: Option<u64>,
    /// Different after each start of the console.
    pub run: u64,
    /// Time that the console slept, in milliseconds.
    pub slept: u64,
    /// Which save is open.
    pub open: Option<usize>,
    /// How often a save was opened.
    pub opened: u64,
    /// Number of calls that touched files of a save.
    pub calls: u64,
    /// Runs before each of these calls, with its number.
    pub on_call: Option<Hook>,
}

pub(crate) struct Host {
    shared: Arc<Mutex<SimSaves>>,
    entries: Option<Vec<fs::DirEntry>>,
}

impl Host {
    pub(crate) fn new(shared: Arc<Mutex<SimSaves>>) -> Self {
        Self { shared, entries: None }
    }

    fn lock(&self) -> MutexGuard<'_, SimSaves> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a call that touches files, and returns the folder of the open save.
    fn call(&self) -> PathBuf {
        let mut saves = self.lock();
        saves.calls += 1;
        if let Some(mut hook) = saves.on_call.take() {
            let n = saves.calls;
            hook(n, &mut saves);
            saves.on_call.get_or_insert(hook);
        }
        let open = saves.open.expect("a save is open");
        saves.saves[open].folder.clone()
    }

    unsafe fn path(&self, path: *const c_char) -> PathBuf {
        let path = unsafe { CStr::from_ptr(path) }.to_str().unwrap();
        self.call().join(path.strip_prefix('/').expect("paths are checked before use"))
    }
}

fn answer(result: io::Result<()>) -> SavesResult {
    match result {
        Ok(()) => SavesResult::Ok,
        Err(e) if e.kind() == io::ErrorKind::NotFound => SavesResult::NotFound,
        Err(_) => SavesResult::Failed,
    }
}

unsafe extern "C" fn now_ms(host: &mut Host) -> u64 {
    // Tests may be slow, so only sleep counts.
    host.lock().slept
}

unsafe extern "C" fn environment(host: &mut Host) -> u32 {
    1 + u32::from(host.lock().is_emummc)
}

unsafe extern "C" fn running(host: &mut Host, title: u64) -> u32 {
    let saves = host.lock();
    if saves.is_blind { 2 } else { saves.running.contains(&title).into() }
}

/// Called by the shim before each request.
#[unsafe(no_mangle)]
unsafe extern "C" fn sim_facts(host: &mut Host, run: &mut u64, is_known: &mut bool, id: &mut u64) {
    let saves = host.lock();
    *run = saves.run;
    *is_known = saves.emummc_id.is_some();
    *id = saves.emummc_id.unwrap_or(0);
}

fn id_of(save: &SimSave) -> SaveId {
    let (title, index, kind) = (save.title, save.index, save.kind);
    SaveId { title, user: save.user.to_le_bytes(), index, kind, zero: [0; 5] }
}

unsafe extern "C" fn save_at(host: &mut Host, at: u32, id: &mut SaveId, size: &mut u64) -> SavesResult {
    let saves = host.lock();
    let Some(save) = saves.saves.get(at as usize) else { return SavesResult::NotFound };
    *id = id_of(save);
    *size = 1 << 20;
    SavesResult::Ok
}

unsafe extern "C" fn open(host: &mut Host, id: &SaveId) -> SavesResult {
    let mut saves = host.lock();
    assert!(saves.open.is_none(), "one save at a time");
    assert!(!saves.running.contains(&id.title), "its title is running");
    let is_it = |s: &SimSave| {
        let i = id_of(s);
        (i.title, i.user, i.index, i.kind) == (id.title, id.user, id.index, id.kind)
    };
    let Some(found) = saves.saves.iter().position(is_it) else { return SavesResult::NotFound };
    saves.open = Some(found);
    saves.opened += 1;
    SavesResult::Ok
}

unsafe extern "C" fn close(host: &mut Host) {
    host.lock().open.take().expect("a save is open");
}

unsafe extern "C" fn revision(host: &mut Host, out: &mut u64) -> SavesResult {
    let saves = host.lock();
    *out = saves.saves[saves.open.expect("a save is open")].revision;
    SavesResult::Ok
}

fn entries(path: &PathBuf) -> io::Result<Vec<fs::DirEntry>> {
    let mut entries: Vec<_> = fs::read_dir(path)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    Ok(entries)
}

unsafe extern "C" fn entry_at(
    host: &mut Host,
    path: *const c_char,
    at: u32,
    out: &mut SaveEntry,
) -> SavesResult {
    if host.entries.is_none() {
        match entries(&unsafe { host.path(path) }) {
            Ok(found) => host.entries = Some(found),
            Err(e) => return answer(Err(e)),
        }
    }
    out.name[0] = 0;
    let Some(entry) = host.entries.as_ref().unwrap().get(at as usize) else { return SavesResult::Ok };
    let name = entry.file_name().into_string().unwrap();
    let Ok(meta) = entry.metadata() else { return SavesResult::Failed };
    out.name[..name.len()].copy_from_slice(name.as_bytes());
    out.name[name.len()] = 0;
    out.is_dir = meta.is_dir();
    out.len = meta.len();
    SavesResult::Ok
}

unsafe extern "C" fn entries_end(host: &mut Host) {
    host.entries = None;
}

unsafe extern "C" fn read(
    host: &mut Host,
    path: *const c_char,
    offset: u64,
    buf: *mut u8,
    len: usize,
    got: &mut usize,
) -> SavesResult {
    let buf = unsafe { std::slice::from_raw_parts_mut(buf, len) };
    let path = unsafe { host.path(path) };
    answer(File::open(path).and_then(|mut f| read_full(&mut f, offset, buf)).map(|n| *got = n))
}

pub(crate) fn backend(host: &mut Host) -> Backend {
    Backend {
        ctx: host,
        now_ms,
        environment,
        running,
        save_at,
        open,
        close,
        revision,
        entry_at,
        entries_end,
        read,
    }
}
