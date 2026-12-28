//! Mounts a stand-in console and uses it through ordinary Windows file
//! functions. Needs WinFsp, so these run only with `--include-ignored`.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use nxbridge_core::{Entry, Meta, Page, Remote, RemoteError, Volume};
use nxbridge_drive::{Drive, MountError, MountOptions};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

#[derive(Default)]
struct State {
    /// `None` is a folder.
    files: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
    offline: AtomicBool,
    reconnects: AtomicUsize,
    damaged_reads: Mutex<usize>,
}

struct Console(Arc<State>);

const MODIFIED: u64 = 1_700_000_000;

fn version(data: &[u8]) -> u64 {
    data.len() as u64 * 256 + u64::from(*data.first().unwrap_or(&0))
}

impl Console {
    fn online(&self) -> Result<(), RemoteError> {
        if self.0.offline.load(Ordering::SeqCst) { Err(RemoteError::Disconnected) } else { Ok(()) }
    }
}

impl Remote for Console {
    fn stat(&mut self, _: &str) -> Result<Meta, RemoteError> {
        unimplemented!()
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        self.online()?;
        Ok(Volume { total: 64 << 30, free: 5 << 30 })
    }

    fn read_at(
        &mut self,
        path: &str,
        expected: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.online()?;
        let mut damaged = self.0.damaged_reads.lock().unwrap();
        if *damaged > 0 {
            *damaged -= 1;
            return Err(RemoteError::Corrupt);
        }
        let files = self.0.files.lock().unwrap();
        let data = files.get(path).and_then(Option::as_ref).ok_or(RemoteError::NotFound)?;
        if version(data) != expected {
            return Err(RemoteError::Changed);
        }
        let data = &data[data.len().min(offset as usize)..];
        let n = data.len().min(buf.len()).min(64 * 1024);
        buf[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        self.online()?;
        let files = self.0.files.lock().unwrap();
        let prefix = if path == "/" { "/".into() } else { format!("{path}/") };
        if path != "/" && files.get(path) != Some(&None) {
            return Err(RemoteError::NotFound);
        }
        let all: Vec<Entry> = files
            .iter()
            .filter_map(|(p, data)| {
                let name = p.strip_prefix(&prefix).filter(|n| !n.contains('/'))?;
                let data_or_empty = data.as_deref().unwrap_or_default();
                let len = data_or_empty.len() as u64;
                let meta = Meta { len, version: version(data_or_empty), modified: MODIFIED };
                Some(Entry { name: name.into(), is_dir: data.is_none(), meta })
            })
            .collect();
        let entries = all.iter().skip(first as usize).take(500).cloned().collect();
        Ok(Page { total: all.len() as u32, entries })
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.0.reconnects.fetch_add(1, Ordering::SeqCst);
        self.online()
    }
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn mount() -> (Drive, PathBuf, Arc<State>) {
    let state = Arc::new(State::default());
    {
        let mut files = state.files.lock().unwrap();
        for dir in ["/Empty", "/Games", "/Games/セーブ データ", "/Many"] {
            files.insert(dir.into(), None);
        }
        files.insert("/Games/セーブ データ/日本語.bin".into(), Some(sample(5_000_001)));
        files.insert("/empty.txt".into(), Some(Vec::new()));
        files.insert("/hello.txt".into(), Some(b"hello".to_vec()));
        for i in 0..2000 {
            files.insert(format!("/Many/a fairly long file name number {i}.txt"), Some(vec![0; i]));
        }
    }
    let options = MountOptions { refresh: Duration::from_millis(200), ..MountOptions::default() };
    let drive = Drive::mount(Console(state.clone()), options).unwrap();
    let root = PathBuf::from(format!("{}\\", drive.mount_point()));
    (drive, root, state)
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
#[ignore = "needs WinFsp"]
fn shows_folders_and_files() {
    let (_drive, root, _) = mount();
    assert_eq!(names(&root), ["Empty", "Games", "Many", "empty.txt", "hello.txt"]);
    assert!(names(&root.join("Empty")).is_empty());
    assert_eq!(names(&root.join("Many")).len(), 2000);
    assert_eq!(fs::read(root.join("hello.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(root.join("empty.txt")).unwrap(), b"");
    assert_eq!(fs::read(root.join("HELLO.TXT")).unwrap(), b"hello");
    let big = root.join("Games").join("セーブ データ").join("日本語.bin");
    assert_eq!(fs::metadata(&big).unwrap().len(), 5_000_001);
    assert!(fs::read(&big).unwrap() == sample(5_000_001));

    let missing = |p: &str| fs::read(root.join(p)).unwrap_err().raw_os_error();
    assert_eq!(missing("none"), Some(2));
    assert_eq!(missing("none\\file"), Some(3));
}

#[test]
#[ignore = "needs WinFsp"]
fn copies_out_with_windows_tools() {
    let (_drive, root, _) = mount();
    let out = std::env::temp_dir().join(format!("nxbridge-copy-{}", std::process::id()));
    let status = Command::new("robocopy")
        .arg(root.join("Games"))
        .arg(&out)
        .args(["/E", "/R:0"])
        .output()
        .unwrap()
        .status;
    let copied = fs::read(out.join("セーブ データ").join("日本語.bin"));
    fs::remove_dir_all(&out).unwrap();
    // 1 means that files were copied and nothing went wrong.
    assert_eq!(status.code(), Some(1));
    assert!(copied.unwrap() == sample(5_000_001));
}

#[test]
#[ignore = "needs WinFsp"]
fn reads_from_many_threads() {
    let (_drive, root, _) = mount();
    let path = root.join("Games").join("セーブ データ").join("日本語.bin");
    let expected = sample(5_000_001);
    thread::scope(|s| {
        for t in 0..8 {
            let (path, expected) = (&path, &expected);
            s.spawn(move || {
                let mut file = File::open(path).unwrap();
                for i in 0..40 {
                    let at = (t * 611_953 + i * 104_729) % expected.len();
                    let mut buf = vec![0; 70_000.min(expected.len() - at)];
                    file.seek(SeekFrom::Start(at as u64)).unwrap();
                    file.read_exact(&mut buf).unwrap();
                    assert!(buf == expected[at..at + buf.len()]);
                }
            });
        }
    });
}

#[test]
#[ignore = "needs WinFsp"]
fn refuses_every_change() {
    let (_drive, root, state) = mount();
    let before = state.files.lock().unwrap().clone();
    let file = root.join("hello.txt");
    assert!(File::create(root.join("new.txt")).is_err());
    assert!(File::create(&file).is_err());
    assert!(OpenOptions::new().write(true).open(&file).is_err());
    assert!(OpenOptions::new().append(true).open(&file).is_err());
    assert!(fs::remove_file(&file).is_err());
    assert!(fs::rename(&file, root.join("other.txt")).is_err());
    assert!(fs::create_dir(root.join("dir")).is_err());
    assert!(fs::remove_dir(root.join("Empty")).is_err());
    assert!(fs::copy(&file, root.join("copy.txt")).is_err());
    let mut permissions = fs::metadata(&file).unwrap().permissions();
    permissions.set_readonly(true);
    assert!(fs::set_permissions(&file, permissions).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"hello");
    assert!(*state.files.lock().unwrap() == before);
}

#[test]
#[ignore = "needs WinFsp"]
fn reports_a_lost_console_and_recovers() {
    let (_drive, root, state) = mount();
    let mut open = File::open(root.join("hello.txt")).unwrap();
    state.offline.store(true, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(500));

    let start = Instant::now();
    assert!(open.read(&mut [0; 5]).is_err());
    assert!(fs::read(root.join("hello.txt")).is_err());
    assert!(fs::read_dir(root.join("Many")).is_err());
    assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());

    state.offline.store(false, Ordering::SeqCst);
    assert!(state.reconnects.load(Ordering::SeqCst) > 0);
    assert_eq!(fs::read(root.join("hello.txt")).unwrap(), b"hello");
    let mut text = String::new();
    open.read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello");
}

#[test]
#[ignore = "needs WinFsp"]
fn never_passes_on_damaged_data() {
    let (_drive, root, state) = mount();
    *state.damaged_reads.lock().unwrap() = 2;
    assert_eq!(fs::read(root.join("hello.txt")).unwrap(), b"hello");
    *state.damaged_reads.lock().unwrap() = usize::MAX;
    assert!(fs::read(root.join("hello.txt")).is_err());
}

#[test]
#[ignore = "needs WinFsp"]
fn notices_changes_on_the_console() {
    let (_drive, root, state) = mount();
    let path = root.join("hello.txt");
    let mut open = File::open(&path).unwrap();
    state.files.lock().unwrap().insert("/hello.txt".into(), Some(b"hi".to_vec()));
    state.files.lock().unwrap().insert("/new.txt".into(), Some(b"new".to_vec()));
    let big = "/Games/セーブ データ/日本語.bin";
    let mut open_big = File::open(root.join(&big[1..])).unwrap();
    open_big.read_exact(&mut [0; 1000]).unwrap();
    state.files.lock().unwrap().get_mut(big).unwrap().as_mut().unwrap()[0] ^= 1;
    thread::sleep(Duration::from_millis(500));
    assert!(open.read(&mut [0; 5]).is_err(), "a file that shrank must not look complete");
    assert!(open_big.read(&mut [0; 1000]).is_err(), "old and new data must not be mixed");
    assert_eq!(fs::read(&path).unwrap(), b"hi");
    assert_eq!(fs::read(root.join("new.txt")).unwrap(), b"new");
}

#[test]
#[ignore = "needs WinFsp"]
fn the_drive_goes_away_when_dropped() {
    let (drive, root, state) = mount();
    // Other tests may be given the letter right afterwards.
    state.files.lock().unwrap().insert("/only here.txt".into(), Some(b"x".to_vec()));
    thread::sleep(Duration::from_millis(500));
    let _open = File::open(root.join("only here.txt")).unwrap();
    drop(drive);
    assert!(File::open(root.join("only here.txt")).is_err());
}

#[test]
#[ignore = "needs WinFsp"]
fn drives_never_share_a_letter() {
    for _ in 0..5 {
        thread::scope(|s| {
            for i in 0..6u8 {
                s.spawn(move || {
                    let (_drive, root, state) = mount();
                    let own = format!("only here {i}.txt");
                    state.files.lock().unwrap().insert(format!("/{own}"), Some(vec![i]));
                    thread::sleep(Duration::from_millis(500));
                    assert_eq!(fs::read(root.join(own)).unwrap(), [i]);
                });
            }
        });
    }
}

#[test]
#[ignore = "needs WinFsp"]
fn refuses_a_letter_in_use() {
    let (drive, root, _) = mount();
    for letter in [drive.mount_point().chars().next().unwrap(), 'C', 'c', '1', 'é'] {
        let options = MountOptions { letter: Some(letter), ..MountOptions::default() };
        let result = Drive::mount(Console(Arc::default()), options);
        assert!(matches!(result, Err(MountError::LetterUnavailable)), "{letter}");
    }
    assert_eq!(fs::read(root.join("hello.txt")).unwrap(), b"hello");
}

#[test]
#[ignore = "needs WinFsp"]
fn shows_times_and_storage_size() {
    let (_drive, root, _) = mount();
    let modified = fs::metadata(root.join("hello.txt")).unwrap().modified().unwrap();
    assert_eq!(modified.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(), MODIFIED);

    let path: Vec<u16> = root.to_str().unwrap().encode_utf16().chain([0]).collect();
    let (mut free, mut total) = (0, 0);
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut free, &mut total, std::ptr::null_mut()) };
    assert_eq!((ok != 0, total, free), (true, 64 << 30, 5 << 30));
}
