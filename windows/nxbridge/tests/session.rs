#![cfg(windows)]

use std::fs;
use std::io;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use console_sim::{Console, Pairing};
use nxbridge::{Settings, Status, Timing, ask, keep_connected, pair};
use nxbridge_core::Remote;
use nxbridge_drive::{Drive, MountError, MountOptions};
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
    cable: Cable,
}

fn paired() -> Fixture {
    let turn = ONE_CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
    let (sd, home) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fs::create_dir(sd.path().join("atmosphere")).unwrap();
    fs::write(sd.path().join("hello.txt"), b"hello").unwrap();
    let settings = Settings::open_in(home.path().into()).unwrap();
    pair(&settings, sd.path()).unwrap();
    let dir = sd.path().join("nxbridge");
    let pairing = Pairing {
        cert: fs::read(dir.join("console.crt")).unwrap(),
        key: fs::read(dir.join("console.key")).unwrap(),
        peers: fs::read(dir.join("paired.bin")).unwrap().as_chunks().0.to_vec(),
    };
    let console = Console::start_paired(sd.path(), 1, pairing).unwrap();
    Fixture { _turn: turn, _dirs: (sd, home), settings: Arc::new(settings), cable: Cable::new(console.addr) }
}

/// Says when it is dropped, like a drive that is removed.
struct FakeDrive(Sender<&'static str>);

impl Drop for FakeDrive {
    fn drop(&mut self) {
        self.0.send("removed").unwrap();
    }
}

fn next(statuses: &Receiver<Status>) -> Status {
    statuses.recv_timeout(PATIENCE).unwrap()
}

fn is_waiting(status: Status, reason: &str) -> bool {
    matches!(status, Status::Waiting(why) if why.contains(reason))
}

#[test]
fn the_drive_follows_the_console() {
    let f = paired();
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let (events, drives) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |mut client: nxbridge::Shared<_>| {
            assert_eq!(client.stat("/hello.txt").unwrap().len, 5);
            Ok((FakeDrive(events.clone()), "X:".to_string()))
        };
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |s| report.send(s.clone()).unwrap());
    });

    assert!(is_waiting(next(&statuses), "no console was found"));
    f.settings.set_address(f.cable.addr).unwrap();
    assert_eq!(next(&statuses), Status::Connected("X:".into()));
    // It stays while nothing happens.
    thread::sleep(TIMING.check * 5);
    assert!(drives.try_recv().is_err());

    f.cable.pull();
    assert_eq!(drives.recv_timeout(PATIENCE), Ok("removed"));
    assert!(is_waiting(next(&statuses), "cannot be reached"));
    f.cable.plug_in();
    assert_eq!(next(&statuses), Status::Connected("X:".into()));

    drop(stop);
    worker.join().unwrap();
    assert_eq!(drives.recv_timeout(PATIENCE), Ok("removed"));
}

#[test]
fn a_short_interruption_keeps_the_drive() {
    let f = paired();
    f.settings.set_address(f.cable.addr).unwrap();
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let (events, drives) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |_| Ok((FakeDrive(events.clone()), "X:".to_string()));
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |s| report.send(s.clone()).unwrap());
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
    f.settings.set_address(nobody).unwrap();

    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |_| Ok(((), "X:".to_string()));
        let search = || places.clone();
        keep_connected(&settings, &TIMING, &stopped, search, mount, |s| report.send(s.clone()).unwrap());
    });
    assert_eq!(next(&statuses), Status::Connected("X:".into()));
    assert_eq!(f.settings.address().unwrap(), Some(f.cable.addr));
    drop(stop);
    worker.join().unwrap();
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
        let mount = |_| -> Result<((), String), MountError> { unreachable!() };
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |s| report.send(s.clone()).unwrap());
    });
    assert!(is_waiting(next(&statuses), "no console is paired"));
    thread::sleep(TIMING.retry * 5);
    drop(stop);
    worker.join().unwrap();
    assert!(statuses.recv().is_err());
}

#[test]
#[ignore = "needs WinFsp"]
fn a_real_drive_comes_and_goes() {
    let f = paired();
    f.settings.set_address(f.cable.addr).unwrap();
    let (stop, stopped) = channel();
    let (report, statuses) = channel();
    let settings = f.settings.clone();
    let worker = thread::spawn(move || {
        let mount = |client| {
            let drive = Drive::mount(client, MountOptions::default())?;
            let place = drive.mount_point();
            Ok((drive, place))
        };
        keep_connected(&settings, &TIMING, &stopped, Vec::new, mount, |s| report.send(s.clone()).unwrap());
    });
    for _ in 0..2 {
        let Status::Connected(place) = next(&statuses) else { panic!("not connected") };
        assert_eq!(fs::read(format!("{place}\\hello.txt")).unwrap(), b"hello");
        f.cable.pull();
        assert!(is_waiting(next(&statuses), "cannot be reached"));
        assert!(fs::read(format!("{place}\\hello.txt")).is_err());
        f.cable.plug_in();
    }
    drop(stop);
    worker.join().unwrap();
}
