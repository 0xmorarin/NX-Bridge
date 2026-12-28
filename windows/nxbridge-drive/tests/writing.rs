//! Changes files through a drive with ordinary Windows functions and programs.
//! The console is the real one's code with a folder as its SD card. Needs WinFsp,
//! so these run only with `--include-ignored`.
#![cfg(windows)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use console_sim::Console;
use nxbridge_core::{Client, Connect, Remote, Store, TrashItem};
use nxbridge_drive::{Content, Drive, Failure, MountOptions, Task, Writing};
use tempfile::TempDir;

/// Connects only while the console is reachable.
struct Network {
    addr: SocketAddr,
    is_offline: Arc<AtomicBool>,
}

struct Stream(TcpStream, Arc<AtomicBool>);

fn while_online(is_offline: &AtomicBool) -> io::Result<()> {
    if is_offline.load(Ordering::SeqCst) { Err(io::ErrorKind::ConnectionReset.into()) } else { Ok(()) }
}

impl Connect for Network {
    type Stream = Stream;
    fn connect(&mut self) -> io::Result<Stream> {
        while_online(&self.is_offline)?;
        let stream = TcpStream::connect(self.addr)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        Ok(Stream(stream, self.is_offline.clone()))
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while_online(&self.1)?;
        self.0.read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        while_online(&self.1)?;
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Bench {
    drive: Option<Drive>,
    root: PathBuf,
    sd: TempDir,
    /// Where the drive keeps what is being written.
    drafts: TempDir,
    pc: TempDir,
    console: Console,
    is_offline: Arc<AtomicBool>,
    failures: Arc<Mutex<Vec<Failure>>>,
}

impl Bench {
    fn new(files: &[(&str, &[u8])]) -> Self {
        let [sd, drafts, pc] = [(); 3].map(|()| TempDir::new().unwrap());
        for (path, data) in files {
            let path = sd.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        let console = Console::start(sd.path(), 1).unwrap();
        let is_offline = Arc::new(AtomicBool::new(false));
        let failures = Arc::new(Mutex::new(Vec::new()));
        let report = failures.clone();
        let writing = Writing {
            folder: drafts.path().into(),
            note: Box::new(|_, _| Ok(())),
            report: Box::new(move |failure| report.lock().unwrap().push(failure)),
        };
        let options =
            MountOptions { refresh: Duration::from_millis(100), max_retries: 1, ..MountOptions::default() };
        let client = Client::new(Network { addr: console.addr, is_offline: is_offline.clone() });
        let drive = Drive::mount_writable(client, options, writing).unwrap();
        let root = PathBuf::from(format!("{}\\", drive.mount_point()));
        Self { drive: Some(drive), root, sd, drafts, pc, console, is_offline, failures }
    }

    fn on_sd(&self, path: &str) -> io::Result<Vec<u8>> {
        fs::read(self.sd.path().join(path))
    }

    /// A file on the PC to copy.
    fn source(&self, data: &[u8]) -> PathBuf {
        let path = self.pc.path().join("source.bin");
        fs::write(&path, data).unwrap();
        path
    }

    fn trash(&self) -> Vec<TrashItem> {
        let start = Instant::now();
        loop {
            let is_offline = Arc::default();
            let mut client = Client::new(Network { addr: self.console.addr, is_offline });
            match client.reconnect().and_then(|()| client.trash_page(0)) {
                Ok(page) => return page.items,
                // It may not have noticed yet that the drive is gone.
                Err(e) => assert!(start.elapsed() < Duration::from_secs(20), "{e}"),
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Ends the drive, so that the console is free for others.
    fn unmount(&mut self) {
        self.wait(|b| b.drafts() == 0);
        self.drive = None;
    }

    fn drafts(&self) -> usize {
        fs::read_dir(self.drafts.path()).unwrap().count()
    }

    fn failures(&self) -> usize {
        self.failures.lock().unwrap().len()
    }

    /// Windows tells the drive a moment later that a file is closed.
    fn wait(&self, until: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !until(self) {
            assert!(start.elapsed() < Duration::from_secs(20), "waited too long");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// What was kept of a file.
fn kept(failure: &Failure) -> Vec<u8> {
    let Task::Store { file, content: Content::Whole } = &failure.what else { panic!("{failure:?}") };
    fs::read(file).unwrap()
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
#[ignore = "needs WinFsp"]
fn copies_files_in() {
    let mut b = Bench::new(&[("ゲーム/old.bin", b"old")]);
    for len in [0, 1, 1024 * 1024, 5_000_001] {
        let data = sample(len);
        let name = format!("ゲーム/新しい {len}.bin");
        assert_eq!(fs::copy(b.source(&data), b.root.join(&name)).unwrap(), len as u64);
        assert!(b.on_sd(&name).unwrap() == data);
        assert!(fs::read(b.root.join(&name)).unwrap() == data);
    }
    // An existing file is replaced, and moves to the trash.
    fs::copy(b.source(b"new"), b.root.join("ゲーム/OLD.bin")).unwrap();
    assert_eq!(b.on_sd("ゲーム/old.bin").unwrap(), b"new");
    assert_eq!(names(&b.root.join("ゲーム")).len(), 5);
    b.unmount();
    let trash = b.trash();
    assert_eq!(trash.len(), 1, "nothing appeared before it was complete: {trash:?}");
    assert!(trash[0].replaced && trash[0].path.as_deref() == Some("/ゲーム/old.bin"));
    assert_eq!(b.failures(), 0);
}

#[test]
#[ignore = "needs WinFsp"]
fn works_with_windows_programs() {
    let b = Bench::new(&[("config/a.txt", b"a")]);
    let folder = b.pc.path().join("mod");
    fs::create_dir_all(folder.join("romfs/データ")).unwrap();
    for i in 0..20 {
        fs::write(folder.join(format!("romfs/データ/{i}.bin")), sample(i * 40_000)).unwrap();
    }
    let out = Command::new("robocopy")
        .arg(&folder)
        .arg(b.root.join("mods"))
        .args(["/E", "/R:0", "/MT:4"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", String::from_utf8_lossy(&out.stdout));
    for i in 0..20 {
        assert!(b.on_sd(&format!("mods/romfs/データ/{i}.bin")).unwrap() == sample(i * 40_000));
    }
    let script = "$ErrorActionPreference = 'Stop'; Set-Location $env:DRIVE
        Set-Content note.txt one; Add-Content note.txt two
        Move-Item note.txt config\\b.txt; Rename-Item config\\b.txt c.txt
        New-Item -ItemType Directory made | Out-Null
        Copy-Item config\\* made; Remove-Item -Recurse mods";
    let out = Command::new("powershell")
        .args(["-NoProfile", "-Command", script])
        .env("DRIVE", &b.root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(b.on_sd("made/c.txt").unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(b.on_sd("made/a.txt").unwrap(), b"a");
    assert!(!b.sd.path().join("mods").exists() && !b.sd.path().join("note.txt").exists());
    assert_eq!(b.failures(), 0);
}

#[test]
#[ignore = "needs WinFsp"]
fn changes_parts_of_files() {
    let mut b = Bench::new(&[("f.bin", &sample(3_000_000))]);
    let mut expected = sample(3_000_000);
    let path = b.root.join("f.bin");
    let mut file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(1_500_000)).unwrap();
    file.write_all(b"changed").unwrap();
    expected[1_500_000..1_500_007].copy_from_slice(b"changed");
    // Others see it, but the console has it only when it is complete.
    assert!(fs::read(&path).unwrap() == expected);
    assert!(b.on_sd("f.bin").unwrap() == sample(3_000_000));
    file.sync_all().unwrap();
    assert!(b.on_sd("f.bin").unwrap() == expected);
    file.set_len(2_000_000).unwrap();
    file.set_len(2_100_000).unwrap();
    expected.truncate(2_000_000);
    expected.resize(2_100_000, 0);
    drop(file);
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"end").unwrap();
    drop(file);
    expected.extend(b"end");
    assert!(b.on_sd("f.bin").unwrap() == expected);
    assert_eq!(fs::metadata(&path).unwrap().len(), 2_100_003);
    b.unmount();
    assert_eq!(b.trash().len(), 3);
}

#[test]
#[ignore = "needs WinFsp"]
fn order_of_writing_does_not_matter() {
    let b = Bench::new(&[]);
    let data = sample(6_000_000);
    for (n, order) in [[2, 0, 1], [0, 2, 1], [1, 2, 0], [0, 1, 2]].into_iter().enumerate() {
        let name = format!("{n}.bin");
        let mut file = File::create(b.root.join(&name)).unwrap();
        file.set_len(6_000_000).unwrap();
        for part in order {
            let at = part * 2_000_000;
            file.seek(SeekFrom::Start(at as u64)).unwrap();
            file.write_all(&data[at..at + 2_000_000]).unwrap();
        }
        // The last write already stored it, so its errors can be noticed.
        assert!(b.on_sd(&name).unwrap() == data, "{order:?}");
        // One that was sent already changes.
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(b"x").unwrap();
        drop(file);
        assert!(b.on_sd(&name).unwrap()[0] == b'x');
    }
    // Something that was sent changes before the rest is there.
    let mut file = File::create(b.root.join("again")).unwrap();
    file.set_len(6_000_000).unwrap();
    file.write_all(&data[..4_000_000]).unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.write_all(&[9; 10]).unwrap();
    file.seek(SeekFrom::Start(4_000_000)).unwrap();
    file.write_all(&data[4_000_000..]).unwrap();
    let stored = b.on_sd("again").unwrap();
    assert!(stored[..10] == [9; 10] && stored[10..] == data[10..]);
}

#[test]
#[ignore = "needs WinFsp"]
fn several_files_at_the_same_time() {
    let b = Bench::new(&[]);
    thread::scope(|s| {
        for i in 0..6usize {
            let root = &b.root;
            s.spawn(move || {
                let mut file = File::create(root.join(format!("{i}"))).unwrap();
                let data = sample(2_500_000 + i);
                if i % 2 == 0 {
                    file.set_len(data.len() as u64).unwrap();
                }
                for part in data.chunks(300_000) {
                    file.write_all(part).unwrap();
                }
            });
        }
    });
    for i in 0..6 {
        assert!(b.on_sd(&format!("{i}")).unwrap() == sample(2_500_000 + i));
    }
    b.wait(|b| b.drafts() == 0);
}

#[test]
#[ignore = "needs WinFsp"]
fn moves_and_deletes() {
    let mut b = Bench::new(&[("a/one.txt", b"1"), ("a/two.txt", b"2"), ("b/three.txt", b"3")]);
    let at = |p: &str| b.root.join(p);
    fs::rename(at("a/one.txt"), at("b/ONE.txt")).unwrap();
    assert_eq!(names(&b.sd.path().join("b")), ["ONE.txt", "three.txt"]);
    // Only the spelling changes.
    fs::rename(at("b/ONE.txt"), at("b/One.txt")).unwrap();
    assert_eq!(names(&b.sd.path().join("b")), ["One.txt", "three.txt"]);
    // Programs save like this.
    fs::rename(at("b/One.txt"), at("b/three.txt")).unwrap();
    assert_eq!(b.on_sd("b/three.txt").unwrap(), b"1");
    fs::rename(at("b"), at("c")).unwrap();
    assert_eq!(fs::read(at("c/three.txt")).unwrap(), b"1");

    assert_eq!(fs::remove_dir(at("a")).unwrap_err().raw_os_error(), Some(145));
    fs::remove_file(at("a/two.txt")).unwrap();
    fs::remove_dir(at("a")).unwrap();
    assert!(!b.sd.path().join("a").exists() && !at("a").exists());
    assert_eq!(fs::create_dir(at("c")).unwrap_err().raw_os_error(), Some(183));
    fs::create_dir(at("d")).unwrap();
    assert!(b.sd.path().join("d").is_dir());
    // What the console never had leaves nothing there.
    let file = File::create(at("d/temporary")).unwrap();
    fs::remove_file(at("d/temporary")).unwrap();
    drop(file);
    assert!(names(&at("d")).is_empty());

    b.unmount();
    let mut paths: Vec<_> = b.trash().into_iter().filter_map(|i| i.path).collect();
    paths.sort();
    assert_eq!(paths, ["/a", "/a/two.txt", "/b/three.txt"]);
    assert_eq!(b.failures(), 0);
}

#[test]
#[ignore = "needs WinFsp"]
fn protected_places_stay_as_they_are() {
    let b = Bench::new(&[("Nintendo/save", b"s"), ("atmosphere/package3", b"p"), ("f", b"f")]);
    let at = |p: &str| b.root.join(p);
    for path in ["Nintendo/new", "atmosphere/package3", "Nintendo/save"] {
        assert!(fs::copy(b.source(b"x"), at(path)).is_err(), "{path}");
        assert!(fs::write(at(path), b"x").is_err() || b.failures() > 0, "{path}");
    }
    for path in ["Nintendo", "atmosphere"] {
        assert!(fs::rename(at(path), at("other")).is_err());
    }
    assert!(fs::create_dir(at("Nintendo/x")).is_err());
    assert!(fs::rename(at("f"), at("Nintendo/f")).is_err());
    assert_eq!(b.on_sd("Nintendo/save").unwrap(), b"s");
    assert_eq!(b.on_sd("atmosphere/package3").unwrap(), b"p");
    assert_eq!(b.on_sd("f").unwrap(), b"f");
    assert_eq!(names(&b.sd.path().join("Nintendo")), ["save"]);
}

#[test]
#[ignore = "needs WinFsp"]
fn a_failed_copy_is_noticed_and_leaves_the_old_file() {
    let b = Bench::new(&[("f.bin", b"old")]);
    let source = b.source(&sample(3_000_000));
    let target = b.root.join("f.bin");

    b.console.knobs.free.store(1_000_000, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(fs::copy(&source, &target).unwrap_err().raw_os_error(), Some(112));
    b.console.knobs.free.store(1 << 40, Ordering::SeqCst);
    assert_eq!(b.on_sd("f.bin").unwrap(), b"old");
    thread::sleep(Duration::from_millis(200));

    let target = b.root.join("g.bin");
    b.console.knobs.decay.store(true, Ordering::SeqCst);
    assert!(fs::copy(&source, &target).is_err());
    assert!(!target.exists());
    fs::copy(&source, &target).unwrap();
    assert!(b.on_sd("g.bin").unwrap() == sample(3_000_000));
}

#[test]
#[ignore = "needs WinFsp"]
fn nothing_is_lost_without_a_connection() {
    let mut b = Bench::new(&[("f.txt", b"old"), ("g.txt", b"g")]);
    let mut file = OpenOptions::new().write(true).open(b.root.join("f.txt")).unwrap();
    file.write_all(b"new").unwrap();
    let mut other = OpenOptions::new().append(true).open(b.root.join("g.txt")).unwrap();
    other.write_all(b"!").unwrap();
    let mut announced = File::create(b.root.join("big")).unwrap();
    announced.set_len(3_000_000).unwrap();
    announced.write_all(&sample(1_500_000)).unwrap();

    b.is_offline.store(true, Ordering::SeqCst);
    assert!(announced.write_all(&sample(1_500_000)).is_err(), "a program that copies has to notice");
    drop(file);
    b.wait(|b| b.failures() == 1);
    {
        let failures = b.failures.lock().unwrap();
        assert_eq!(failures[0].path, "/f.txt");
        assert_eq!(kept(&failures[0]), b"new");
    }
    assert_eq!(b.on_sd("f.txt").unwrap(), b"old");

    // It works again as soon as the console is back.
    b.is_offline.store(false, Ordering::SeqCst);
    announced.seek(SeekFrom::Start(1_500_000)).unwrap();
    announced.write_all(&sample(1_500_000)).unwrap();
    assert!(b.on_sd("big").unwrap() == [sample(1_500_000), sample(1_500_000)].concat());

    // The drive goes away while a program has a changed file open.
    b.is_offline.store(true, Ordering::SeqCst);
    b.drive = None;
    let failures = b.failures.lock().unwrap();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert_eq!(kept(&failures[1]), b"g!");
    assert_eq!(b.on_sd("g.txt").unwrap(), b"g");
}

#[test]
#[ignore = "needs WinFsp"]
fn changes_made_on_the_console_are_not_overwritten() {
    let b = Bench::new(&[("f.txt", b"old"), ("same time.txt", b"aaa")]);
    for (name, theirs) in [("f.txt", &b"longer"[..]), ("same time.txt", b"bbb")] {
        let path = b.sd.path().join(name);
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let mut file = OpenOptions::new().append(true).open(b.root.join(name)).unwrap();
        file.write_all(b"mine").unwrap();
        fs::write(&path, theirs).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
        assert!(file.sync_all().is_err());
        drop(file);
        assert_eq!(b.on_sd(name).unwrap(), theirs);
    }
    b.wait(|b| b.failures() == 2);
    let failures = b.failures.lock().unwrap();
    let kept: Vec<_> = failures.iter().map(kept).collect();
    assert_eq!(kept, [&b"oldmine"[..], b"aaamine"]);
}

#[test]
#[ignore = "needs WinFsp"]
fn open_files_and_folders_are_moved_safely() {
    let b = Bench::new(&[("f", b"f"), ("d/x", b"x"), ("t", b"t")]);
    let at = |p: &str| b.root.join(p);
    let append = |p: &str| OpenOptions::new().append(true).open(at(p)).unwrap();
    let (mut one, mut other) = (append("f"), append("f"));
    one.write_all(b"1").unwrap();
    fs::rename(at("f"), at("g")).unwrap();
    fs::write(at("f"), b"new").unwrap();
    other.write_all(b"2").unwrap();
    one.write_all(b"3").unwrap();
    drop((one, other));
    b.wait(|b| b.on_sd("g").unwrap() == b"f123");
    assert_eq!(b.on_sd("f").unwrap(), b"new");

    // What is in use stays where it is.
    let (mut x, mut t) = (append("d/x"), append("t"));
    x.write_all(b"1").unwrap();
    t.write_all(b"1").unwrap();
    assert!(fs::rename(at("d"), at("e")).is_err());
    assert!(fs::rename(at("g"), at("t")).is_err());
    drop((x, t));
    b.wait(|b| b.on_sd("d/x").unwrap() == b"x1" && b.on_sd("t").unwrap() == b"t1");
    assert_eq!(b.on_sd("g").unwrap(), b"f123");
    fs::rename(at("d"), at("e")).unwrap();
    assert_eq!(b.on_sd("e/x").unwrap(), b"x1");
    b.wait(|b| b.drafts() == 0);
    assert_eq!(b.failures(), 0);
}

#[test]
#[ignore = "needs WinFsp"]
fn programs_that_get_in_each_others_way_never_mix_files() {
    let mut b = Bench::new(&[("d/keep", b"keep")]);
    // Each content tells what it is, so that a mixture or a part is noticed.
    let is_whole = |data: &[u8]| {
        data.is_empty() || (data.len() == 70_000 + data[0] as usize && data.iter().all(|x| *x == data[0]))
    };
    thread::scope(|s| {
        for worker in 0..4u8 {
            let root = &b.root;
            s.spawn(move || {
                for i in 0..30u8 {
                    let n = worker * 40 + i + 1;
                    let [from, to] = [n % 3, (n / 3) % 3].map(|n| root.join(["a", "b", "d/c"][n as usize]));
                    // Most of these can fail, as others are at work.
                    match n % 4 {
                        0 => drop(fs::rename(&from, &to)),
                        1 => drop(fs::remove_file(&from)),
                        _ => {
                            // Nobody else writes to it meanwhile, as with real programs.
                            let own = root.join(format!("own {worker}"));
                            fs::write(&own, vec![n; 70_000 + n as usize]).unwrap();
                            drop(fs::rename(&own, &to));
                        }
                    }
                    if let Ok(data) = fs::read(&from) {
                        assert!(is_whole(&data), "{from:?}: {} bytes", data.len());
                    }
                }
            });
        }
    });
    b.unmount();
    for name in ["a", "b", "d/c"] {
        if let Ok(data) = b.on_sd(name) {
            assert!(is_whole(&data), "{name}: {} bytes", data.len());
        }
    }
    assert_eq!(b.on_sd("d/keep").unwrap(), b"keep");
}
