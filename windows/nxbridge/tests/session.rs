#![cfg(windows)]

use std::fs;
use std::io;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use console_sim::{Console, Pairing};
use nxbridge::{
    Overview, Problem, Settings, Status, Timing, ask, keep_connected, mount_console, pair, unpair,
};
use nxbridge_core::Remote;
use nxbridge_core::tls::Fingerprint;
use nxbridge_drive::MountError;
use tempfile::TempDir;

const TIMING: Timing = Timing {
    timeout: Duration::from_secs(5),
    check: Duration::from_millis(100),
    retry: Duration::from_millis(50),
    grace: Duration::from_secs(2),
};
const PATIENCE: Duration = Duration::from_secs(20);

/// A network cable in front of the console that can be pulled out.
struct Cable {
    addr: SocketAddr,
    plugged: Arc<AtomicBool>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Cable {
    fn new(console: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cable = Self {
            addr: listener.local_addr().unwrap(),
            plugged: Arc::new(AtomicBool::new(true)),
            open: Arc::default(),
        };
        let (plugged, open) = (cable.plugged.clone(), cable.open.clone());
        thread::spawn(move || {
            for a in listener.incoming().flatten() {
                if !plugged.load(Ordering::SeqCst) {
                    continue;
                }
                let b = TcpStream::connect(console).unwrap();
                for (from, to) in [(&a, &b), (&b, &a)] {
                    let (mut from, mut to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
                    thread::spawn(move || {
                        let _ = io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
                open.lock().unwrap().extend([a, b]);
            }
        });
        cable
    }

    fn pull(&self) {
        self.plugged.store(false, Ordering::SeqCst);
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn plug_in(&self) {
        self.plugged.store(true, Ordering::SeqCst);
    }
}

/// Held while a console runs. Its encryption is not made for several consoles
/// in one process.
static ONE_CONSOLE: Mutex<()> = Mutex::new(());

struct Fixture {
    _turn: MutexGuard<'static, ()>,
    _dirs: (TempDir, TempDir),
    settings: Arc<Settings>,
    id: Fingerprint,
    cable: Cable,
}

fn paired() -> Fixture {
    let turn = ONE_CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
    let (sd, home) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fs::create_dir(sd.path().join("atmosphere")).unwrap();
    fs::write(sd.path().join("hello.txt"), b"hello").unwrap();
    let settings = Settings::open_in(home.path().into()).unwrap();
    let id = pair(&settings, sd.path()).unwrap();
    let cable = Cable::new(start_console(sd.path()));
    Fixture { _turn: turn, _dirs: (sd, home), settings: Arc::new(settings), id, cable }
}

/// Starts the console with this SD card.
fn start_console(sd: &Path) -> SocketAddr {
    Console::start_paired(sd, 1, pairing_on(sd)).unwrap().addr
}

fn pairing_on(sd: &Path) -> Pairing {
    let dir = sd.join("nxbridge");
    Pairing {
        cert: fs::read(dir.join("console.crt")).unwrap(),
        key: fs::read(dir.join("console.key")).unwrap(),
        peers: fs::read(dir.join("paired.bin")).unwrap().as_chunks().0.to_vec(),
    }
}

/// A console in a process of its own.
struct OtherConsole {
    process: Child,
    sd: TempDir,
}

const OTHER_SD: &str = "TEST_CONSOLE_SD";

impl OtherConsole {
    fn paired(settings: &Settings) -> (Self, Fingerprint, SocketAddr) {
        let sd = TempDir::new().unwrap();
        fs::create_dir(sd.path().join("atmosphere")).unwrap();
        fs::write(sd.path().join("hello.txt"), b"hello, too").unwrap();
        let id = pair(settings, sd.path()).unwrap();
        let process = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "run_the_other_console"])
            .env(OTHER_SD, sd.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let other = Self { process, sd };
        let start = Instant::now();
        loop {
            let text = fs::read_to_string(other.sd.path().join("address")).unwrap_or_default();
            if let Ok(addr) = text.parse() {
                return (other, id, addr);
            }
            assert!(start.elapsed() < PATIENCE);
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OtherConsole {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
#[ignore = "only a helper of other tests"]
fn run_the_other_console() {
    let Some(sd) = std::env::var_os(OTHER_SD).map(PathBuf::from) else { return };
    let addr = start_console(&sd);
    // Renamed, so that it is never read half written.
    fs::write(sd.join("address.new"), addr.to_string()).unwrap();
    fs::rename(sd.join("address.new"), sd.join("address")).unwrap();
    // Normally it is ended long before that.
    thread::sleep(PATIENCE * 3);
}

/// The status of the only console, or why there is none.
fn only(overview: &Overview) -> Status {
    match &overview.consoles[..] {
        [] => Status::Waiting(overview.problem.clone().unwrap()),
        [(_, status)] => status.clone(),
        _ => panic!("several consoles"),
    }
}

/// Says when it is dropped, like a drive that is removed.
struct FakeDrive(Sender<&'static str>);

impl Drop for FakeDrive {
    fn drop(&mut self) {
        self.0.send("removed").unwrap();
    }
}

/// The next status, except that nothing is known yet.
fn next(statuses: &Receiver<Status>) -> Status {
    loop {
        let status = statuses.recv_timeout(PATIENCE).unwrap();
        if status != Status::Waiting(Problem::Starting) {
            return status;
        }
    }
}

fn is_waiting(status: Status, reason: Problem) -> bool {
    status == Status::Waiting(reason)
}

#[test]
fn the_drive_follows_the_console() {
    let f = paired();
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let (events, drives) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |_, mut client: nxbridge::Shared<_>| {
            assert_eq!(client.stat("/hello.txt").unwrap().len, 5);
            Ok((FakeDrive(events.clone()), "X:".to_string()))
        };
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |o| report.send(only(o)).unwrap());
    });

    assert!(is_waiting(next(&statuses), Problem::NotFound));
    f.settings.set_address(f.id, f.cable.addr).unwrap();
    assert_eq!(next(&statuses), Status::Connected("X:".into()));
    // It stays while nothing happens.
    thread::sleep(TIMING.check * 5);
    assert!(drives.try_recv().is_err());

    f.cable.pull();
    assert_eq!(drives.recv_timeout(PATIENCE), Ok("removed"));
    assert!(is_waiting(next(&statuses), Problem::Unreachable));
    f.cable.plug_in();
    assert_eq!(next(&statuses), Status::Connected("X:".into()));

    drop(stop);
    worker.join().unwrap();
    assert_eq!(drives.recv_timeout(PATIENCE), Ok("removed"));
}

#[test]
fn a_short_interruption_keeps_the_drive() {
    let f = paired();
    f.settings.set_address(f.id, f.cable.addr).unwrap();
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let (events, drives) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |_, _| Ok((FakeDrive(events.clone()), "X:".to_string()));
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |o| report.send(only(o)).unwrap());
    });
    assert_eq!(next(&statuses), Status::Connected("X:".into()));
    for _ in 0..3 {
        for stream in f.cable.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        thread::sleep(TIMING.check * 3);
    }
    assert!(drives.try_recv().is_err());
    assert!(statuses.try_recv().is_err());
    drop(stop);
    worker.join().unwrap();
}

#[test]
fn a_console_that_moved_is_found() {
    let f = paired();
    // Neither the remembered place nor the first answer is the console.
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let impostor = TcpListener::bind("127.0.0.1:0").unwrap();
    let places = vec![impostor.local_addr().unwrap(), f.cable.addr];
    thread::spawn(move || impostor.incoming().for_each(drop));
    f.settings.set_address(f.id, nobody).unwrap();

    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |_, _| Ok(((), "X:".to_string()));
        let search = || places.clone();
        keep_connected(&settings, &TIMING, &stopped, search, mount, |o| report.send(only(o)).unwrap());
    });
    assert_eq!(next(&statuses), Status::Connected("X:".into()));
    assert_eq!(f.settings.address(f.id).unwrap(), Some(f.cable.addr));
    drop(stop);
    worker.join().unwrap();
}

/// Waits until both consoles have these statuses.
fn wait_for(overviews: &Receiver<Overview>, expected: [(Fingerprint, &str); 2]) {
    let is_expected = |o: &Overview| {
        expected.iter().all(|(id, place)| {
            o.consoles.iter().any(|(c, status)| {
                c == id
                    && match status {
                        Status::Connected(p) => p == place,
                        Status::Waiting(why) => place.is_empty() && *why != Problem::Starting,
                    }
            })
        })
    };
    let start = Instant::now();
    while !is_expected(&overviews.recv_timeout(PATIENCE).unwrap()) {
        assert!(start.elapsed() < PATIENCE);
    }
}

#[test]
fn several_consoles_have_drives_at_the_same_time() {
    let f = paired();
    let (other, other_id, other_addr) = OtherConsole::paired(&f.settings);
    let places = [other_addr, f.cable.addr];
    let (stop, stopped) = channel();
    let (report, overviews) = channel();
    let (settings, id) = (f.settings.clone(), f.id);
    let worker = thread::spawn(move || {
        // Each drive has to show the console that it is said to be of.
        let mount = |console, mut client: nxbridge::Shared<_>| {
            let (len, place) = if console == id { (5, "N:") } else { (10, "X:") };
            assert_eq!(client.stat("/hello.txt").unwrap().len, len);
            Ok(((), place.to_string()))
        };
        let search = || places.to_vec();
        keep_connected(&settings, &TIMING, &stopped, search, mount, |o| report.send(o.clone()).unwrap());
    });
    wait_for(&overviews, [(f.id, "N:"), (other_id, "X:")]);
    assert_eq!(f.settings.address(f.id).unwrap(), Some(f.cable.addr));
    assert_eq!(f.settings.address(other_id).unwrap(), Some(other_addr));

    // One that goes away does not disturb the other.
    f.cable.pull();
    wait_for(&overviews, [(f.id, ""), (other_id, "X:")]);
    f.cable.plug_in();
    wait_for(&overviews, [(f.id, "N:"), (other_id, "X:")]);

    // One that is no longer paired disappears.
    unpair(&f.settings, other.sd.path()).unwrap();
    let start = Instant::now();
    while overviews.recv_timeout(PATIENCE).unwrap().consoles.len() != 1 {
        assert!(start.elapsed() < PATIENCE);
    }
    drop(stop);
    worker.join().unwrap();
}

#[test]
fn notes_are_kept_for_each_console() {
    let home = TempDir::new().unwrap();
    let settings = Settings::open_in(home.path().into()).unwrap();
    let (a, b) = (Fingerprint([1; 32]), Fingerprint([2; 32]));
    settings.add_console(a).unwrap();
    settings.add_console(b).unwrap();
    settings.set_letter(a, 'N').unwrap();
    settings.set_letter(b, 'X').unwrap();
    settings.set_name(a, " 居間の\u{7}Switch ").unwrap();
    assert_eq!(settings.name(a).unwrap().as_deref(), Some("居間のSwitch"));
    // Never half a character.
    settings.set_name(b, &format!("x{}", "🎮".repeat(20))).unwrap();
    assert_eq!(settings.name(b).unwrap(), Some(format!("x{}", "🎮".repeat(15))));
    settings.set_name(b, "  ").unwrap();
    assert_eq!(settings.name(b).unwrap(), None);
    assert_eq!(settings.letter(a).unwrap(), Some('N'));
    settings.remove_console(a).unwrap();
    assert_eq!(settings.letter(a).unwrap(), None);
    assert_eq!(settings.name(a).unwrap(), None);
    assert_eq!(settings.letter(b).unwrap(), Some('X'));
    assert_eq!(settings.consoles().unwrap(), [b]);
}

#[test]
fn only_proper_answers_count() {
    let device = |answer: &'static [u8]| {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        thread::spawn(move || {
            let mut buf = [0; 64];
            let (len, from) = socket.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..len], b"NXBRIDGE-FIND-1\0");
            for _ in 0..2 {
                socket.send_to(answer, from).unwrap();
            }
        });
        addr
    };
    let console = device(b"NXBRIDGE-HERE-1\0");
    let targets = [device(b"NXBRIDGE-HERE-1\0 and more"), device(b""), device(b"NXBRIDGE-FIND-1\0"), console];
    assert_eq!(ask(&targets, Duration::from_millis(500)).unwrap(), [console]);
}

#[test]
fn problems_are_reported_once() {
    let home = TempDir::new().unwrap();
    let settings = Settings::open_in(home.path().into()).unwrap();
    let (stop, stopped) = channel::<()>();
    let (report, statuses) = channel();
    let worker = thread::spawn(move || {
        let mount = |_, _| -> Result<((), String), MountError> { unreachable!() };
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |o| report.send(only(o)).unwrap());
    });
    assert!(is_waiting(next(&statuses), Problem::NothingPaired));
    thread::sleep(TIMING.retry * 5);
    drop(stop);
    worker.join().unwrap();
    assert!(statuses.recv().is_err());
}

#[test]
#[ignore = "needs WinFsp"]
fn a_real_drive_comes_and_goes() {
    let f = paired();
    f.settings.set_address(f.id, f.cable.addr).unwrap();
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |id, client| mount_console(&settings, id, client, None);
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |o| report.send(only(o)).unwrap());
    });
    for _ in 0..2 {
        let Status::Connected(place) = next(&statuses) else { panic!("not connected") };
        assert_eq!(fs::read(format!("{place}\\hello.txt")).unwrap(), b"hello");
        f.cable.pull();
        assert!(is_waiting(next(&statuses), Problem::Unreachable));
        assert!(fs::read(format!("{place}\\hello.txt")).is_err());
        f.cable.plug_in();
    }
    drop(stop);
    worker.join().unwrap();
}

#[cfg(feature = "writing")]
#[test]
#[ignore = "needs WinFsp"]
fn a_change_that_the_console_refuses_is_kept() {
    use std::io::Write;

    use nxbridge::{Content, Reason, Task, UnsavedFiles, Why, mount_writable};

    let f = paired();
    f.settings.set_address(f.id, f.cable.addr).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let unsaved = UnsavedFiles::open_in(dir.path().into());
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let (tell, told) = channel();
    let (settings, all) = (f.settings.clone(), unsaved.clone());
    let worker = thread::spawn(move || {
        let mount = |id, client| {
            let tell = tell.clone();
            mount_writable(&settings, id, client, None, &all, move |u| tell.send(u.clone()).unwrap())
        };
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |o| report.send(only(o)).unwrap());
    });
    let Status::Connected(place) = next(&statuses) else { panic!("not connected") };
    let on_drive = format!("{place}\\hello.txt");
    fs::write(&on_drive, b"one").unwrap();
    assert_eq!(fs::read(f._dirs.0.path().join("hello.txt")).unwrap(), b"one");
    let list = || {
        let (list, result) = unsaved.list();
        result.unwrap();
        list
    };
    assert_eq!(list(), []);

    let mut open = fs::File::options().write(true).open(&on_drive).unwrap();
    open.write_all(b"two").unwrap();
    // A program on the console is faster.
    fs::write(f._dirs.0.path().join("hello.txt"), b"game").unwrap();
    drop(open);
    let one = told.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!((&*one.path, &one.reason), ("/hello.txt", &Reason::Failed(Why::Conflict)));
    let Task::Store { file, content: Content::Whole } = &one.what else { panic!("{one:?}") };
    assert_eq!(fs::read(file).unwrap(), b"two");
    assert_eq!(fs::read(f._dirs.0.path().join("hello.txt")).unwrap(), b"game");
    assert_eq!(list(), [one]);
    drop(stop);
    worker.join().unwrap();
}

#[cfg(feature = "writing")]
#[test]
#[ignore = "needs WinFsp"]
fn a_console_that_refuses_changes_has_a_read_only_drive() {
    use nxbridge::{UnsavedFiles, mount_writable};
    use nxbridge_core::{Client, tls::TlsConnector};

    let f = paired();
    let sd = f._dirs.0.path();
    let console = Console::start_with_saves(sd, Some(pairing_on(sd)), Default::default()).unwrap();
    let identity = f.settings.identity().unwrap();
    let mut client = Client::new(TlsConnector::new(console.addr, f.id, &identity, PATIENCE).unwrap());
    client.reconnect().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let unsaved = UnsavedFiles::open_in(dir.path().into());
    let (_drive, place) = mount_writable(&f.settings, f.id, client, None, &unsaved, |_| ()).unwrap();
    assert_eq!(fs::read(format!("{place}\\hello.txt")).unwrap(), b"hello");
    // At once, with ERROR_ACCESS_DENIED or ERROR_WRITE_PROTECT.
    let refused = |r: io::Result<()>| assert!(matches!(r.unwrap_err().raw_os_error(), Some(5 | 19)));
    refused(fs::write(format!("{place}\\new.txt"), b"new"));
    refused(fs::write(format!("{place}\\hello.txt"), b"new"));
    refused(fs::remove_file(format!("{place}\\hello.txt")));
    assert_eq!(fs::read(sd.join("hello.txt")).unwrap(), b"hello");
    assert_eq!(unsaved.list().0, []);
}

const CYCLES: &str = "TEST_CYCLES";

/// Handles and private memory in bytes that this process has.
fn resources() -> (u32, usize) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut handles = 0;
    let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&memory) as u32;
    unsafe {
        assert_ne!(GetProcessHandleCount(GetCurrentProcess(), &mut handles), 0);
        let to = (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>();
        assert_ne!(K32GetProcessMemoryInfo(GetCurrentProcess(), to, size), 0);
    }
    (handles, memory.PrivateUsage)
}

/// In a process of its own, since others would change what is measured.
#[test]
fn nothing_piles_up() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--exact", "--nocapture", "connect_again_and_again"]);
    if std::env::var_os(CYCLES).is_none() {
        command.env(CYCLES, "100");
    }
    assert!(command.status().unwrap().success());
}

#[test]
#[ignore = "only a helper of another test"]
fn connect_again_and_again() {
    let Some(cycles) = std::env::var(CYCLES).ok().and_then(|n| n.parse::<u32>().ok()) else { return };
    let f = paired();
    let step = Duration::from_millis(5);
    let timing = Timing { check: step, retry: step, grace: Duration::ZERO, ..TIMING };
    let (stop, stopped) = channel();
    let (report, events) = channel();
    let (settings, addr) = (f.settings.clone(), f.cable.addr);
    thread::scope(|scope| {
        scope.spawn(move || {
            let mount = |_, mut client: nxbridge::Shared<_>| {
                let meta = client.stat("/hello.txt").unwrap();
                let mut hello = [0; 5];
                client.read_at("/hello.txt", meta.version, 0, &mut hello).unwrap();
                assert_eq!(&hello, b"hello");
                report.send("mounted").unwrap();
                Ok((FakeDrive(report.clone()), "X:".into()))
            };
            keep_connected(&settings, &timing, &stopped, || vec![addr], mount, |_| ());
        });
        let mut settled = None;
        for cycle in 0..=cycles {
            assert_eq!(events.recv_timeout(PATIENCE).unwrap(), "mounted");
            if cycle % (cycles / 4) == 0 {
                let now = resources();
                println!("after {cycle}: {} handles, {} KB", now.0, now.1 / 1024);
                // The first ones fill what is kept for later use.
                if cycle == cycles / 4 {
                    settled = Some(now);
                }
            }
            f.cable.pull();
            assert_eq!(events.recv_timeout(PATIENCE).unwrap(), "removed");
            f.cable.plug_in();
        }
        let (now, settled) = (resources(), settled.unwrap());
        drop(stop);
        let more = cycles - cycles / 4;
        assert!(now.0 < settled.0 + more / 4, "handles pile up");
        assert!(now.1 < settled.1 + more as usize * 4096 + (1 << 20), "memory piles up");
    });
}
