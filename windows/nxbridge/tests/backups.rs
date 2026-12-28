//! Another program asks for backups of a simulated console.
#![cfg(windows)]

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use console_sim::{Console, Pairing, SimSave, SimSaves};
use nxbridge::{
    BackupClient, BackupService, Event, KEPT, Pace, SaveProblem, Settings, Shared, Timing, Traffic,
    keep_connected, pair,
};
use nxbridge_backup::{Environment, Folders, Kind, check};
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{Remote, SaveId};
use tempfile::TempDir;

/// Held while a console runs. Its encryption is not made for several consoles
/// in one process.
static ONE_CONSOLE: Mutex<()> = Mutex::new(());

const GAME: u64 = 0x0100_0000_0001_0000;
const PACE: Pace = Pace {
    waiting: Duration::from_millis(20),
    all: Duration::from_millis(100),
    gap: Duration::from_millis(1),
};
const SAVE: SaveId = SaveId { title: GAME, user: 7, kind: Kind::Account, index: 0 };

struct Setup {
    _turn: MutexGuard<'static, ()>,
    dir: TempDir,
    saves: Arc<Mutex<SimSaves>>,
    id: Fingerprint,
    addr: SocketAddr,
    settings: Arc<Settings>,
}

impl Setup {
    fn new(offers: bool) -> Self {
        let turn = ONE_CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = TempDir::new().unwrap();
        let sd = dir.path().join("sd");
        fs::create_dir_all(sd.join("atmosphere")).unwrap();
        let settings = Settings::open_in(dir.path().join("settings")).unwrap();
        let id = pair(&settings, &sd).unwrap();
        settings.set_backup_folder(dir.path().join("backups").to_str().unwrap()).unwrap();
        let read = |name: &str| fs::read(sd.join("nxbridge").join(name)).unwrap();
        let peers = read("paired.bin").as_chunks().0.to_vec();
        let pairing = Pairing { cert: read("console.crt"), key: read("console.key"), peers };
        let folder = dir.path().join("save");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("セーブ"), vec![5; 3_000_000]).unwrap();
        fs::write(sd.join("hello.txt"), b"hello").unwrap();
        let save = SimSave { title: GAME, user: 7, kind: 1, index: 0, folder, revision: 1 };
        let saves = Arc::new(Mutex::new(SimSaves { saves: vec![save], ..SimSaves::default() }));
        let console = if offers {
            Console::start_with_saves(&sd, Some(pairing), saves.clone())
        } else {
            Console::start_paired(&sd, 1, pairing)
        };
        Self { _turn: turn, dir, saves, id, addr: console.unwrap().addr, settings: Arc::new(settings) }
    }

    /// Runs `test` while the console is connected.
    fn run(&self, name: &str, test: impl FnOnce(BackupClient, Shared<nxbridge_core::tls::TlsConnector>)) {
        let name = format!("NX Bridge test {name} {}", std::process::id());
        let service = BackupService::new(self.settings.clone());
        service.start_as(&name).unwrap();
        service.start_automatic(PACE);
        let client = BackupClient::of(&name);
        assert_eq!(client.saves(self.id), Err(SaveProblem::NotConnected));
        let ((stop, stopped), (sender, mounted)) = (channel(), channel());
        let sender = Mutex::new(sender);
        thread::scope(|scope| {
            let (sender, service) = (&sender, &service);
            scope.spawn(move || {
                let search = || vec![self.addr];
                let mount = |console, shared: Shared<_>| {
                    sender.lock().unwrap().send(shared.clone()).unwrap();
                    Ok((service.offer(console, shared), "N:".into()))
                };
                let timing = Timing { retry: Duration::from_millis(50), ..Timing::default() };
                keep_connected(&self.settings, &timing, &stopped, search, mount, |_| ());
            });
            let shared = mounted.recv_timeout(Duration::from_secs(20)).unwrap();
            while client.saves(self.id) == Err(SaveProblem::NotConnected) {
                thread::sleep(Duration::from_millis(5));
            }
            // Ends the other thread if the test fails.
            let _stop = stop;
            test(BackupClient::of(&name), shared);
        });
        assert_eq!(client.saves(self.id), Err(SaveProblem::NotConnected));
    }

    /// Waits for a number of automatic backups, and that there are no more.
    fn wait_for_backups(&self, count: usize) {
        let folders = Folders::new(self.dir.path().join("backups"));
        let start = Instant::now();
        while folders.list().unwrap().len() < count {
            assert!(start.elapsed() < Duration::from_secs(20), "there are not {count}");
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(5 * PACE.all);
        assert_eq!(folders.list().unwrap().len(), count);
    }

    fn events(&self) -> Vec<Event> {
        self.settings.activity().unwrap().into_iter().map(|a| a.event).collect()
    }

    fn backups(&self) -> Vec<PathBuf> {
        let root = self.dir.path().join("backups");
        let left = fs::read_dir(root.join(".incomplete"));
        assert_eq!(left.map_or(0, Iterator::count), 0, "something is left over");
        Folders::new(root).list().unwrap().into_iter().map(|b| b.folder).collect()
    }
}

#[test]
fn another_program_gets_a_backup() {
    let setup = Setup::new(true);
    setup.run("whole", |client, mut drive| {
        // The console ends a connection that is not used for ten seconds, which
        // must not matter.
        thread::sleep(Duration::from_millis(10_500));
        let (environment, saves) = client.saves(setup.id).unwrap();
        assert_eq!(environment, Environment::SysMmc);
        assert_eq!(saves.iter().map(|s| s.id).collect::<Vec<_>>(), [SAVE]);
        assert_eq!(client.traffic(setup.id), Ok(Traffic::default()));

        let mut told = Vec::new();
        let folder = client.back_up(setup.id, &SAVE, |done, total| {
            told.push((done, total));
            true
        });
        let folder = folder.unwrap();
        assert!(!told.is_empty() && told.is_sorted(), "{told:?}");
        assert_eq!(setup.backups(), std::slice::from_ref(&folder));
        assert_eq!(setup.events(), [Event::BackedUp { save: SAVE, is_automatic: false }]);
        let manifest = check(&folder).unwrap();
        assert_eq!((manifest.save.console, manifest.save.title), (setup.id, GAME));
        // The drive uses the same connection.
        let version = drive.stat("/hello.txt").unwrap().version;
        let before = client.traffic(setup.id).unwrap();
        assert!(before.received >= 3_000_000 && before.sent == 0, "{before:?}");
        assert_eq!(drive.read_at("/hello.txt", version, 0, &mut [0; 5]), Ok(5));
        assert_eq!(client.traffic(setup.id), Ok(Traffic { received: before.received + 5, sent: 0 }));
    });
}

#[test]
fn the_reason_of_a_failure_is_told() {
    let setup = Setup::new(true);
    setup.run("failures", |client, _| {
        let back_up = |save: &SaveId| client.back_up(setup.id, save, |_, _| true);
        setup.saves.lock().unwrap().running = vec![GAME];
        assert_eq!(back_up(&SAVE), Err(SaveProblem::Running));
        // Its list is still there.
        assert_eq!(client.saves(setup.id).unwrap().1.len(), 1);
        setup.saves.lock().unwrap().running.clear();
        assert_eq!(back_up(&SaveId { user: 8, ..SAVE }), Err(SaveProblem::NotFound));
        let other = Fingerprint([1; 32]);
        assert_eq!(client.back_up(other, &SAVE, |_, _| true), Err(SaveProblem::NotConnected));
        setup.saves.lock().unwrap().on_call = Some(Box::new(|_, saves| saves.saves[0].revision += 1));
        assert_eq!(back_up(&SAVE), Err(SaveProblem::KeepsChanging));
        assert!(setup.backups().is_empty());
        let failed = |save, why| Event::Failed { save: Some(save), why };
        let other = SaveId { user: 8, ..SAVE };
        let all = [
            failed(SAVE, SaveProblem::Running),
            failed(other, SaveProblem::NotFound),
            failed(SAVE, SaveProblem::KeepsChanging),
        ];
        assert_eq!(setup.events(), all);
    });
}

#[test]
fn leaving_cancels_the_backup() {
    let setup = Setup::new(true);
    setup.run("cancel", |client, _| {
        // Slow enough for some lines with the progress.
        setup.saves.lock().unwrap().on_call = Some(Box::new(|_, _| thread::sleep(Duration::from_millis(20))));
        assert_eq!(client.back_up(setup.id, &SAVE, |_, _| false), Err(SaveProblem::Cancelled));
        // Waits for its end, as there is one at a time.
        client.saves(setup.id).unwrap();
        assert!(setup.backups().is_empty());
        assert!(setup.saves.lock().unwrap().open.is_none());
        assert_eq!(setup.events(), [], "the user knows");
        setup.saves.lock().unwrap().on_call = None;
        client.back_up(setup.id, &SAVE, |_, _| true).unwrap();
        assert_eq!(setup.backups().len(), 1);
    });
}

#[test]
fn consoles_need_not_offer_saves() {
    let setup = Setup::new(false);
    setup.run("without", |client, mut drive| {
        assert_eq!(client.saves(setup.id), Err(SaveProblem::NoSaves));
        assert_eq!(client.back_up(setup.id, &SAVE, |_, _| true), Err(SaveProblem::NoSaves));
        assert_eq!(drive.stat("/hello.txt").unwrap().len, 5);
    });
}

#[test]
fn nobody_may_be_there() {
    let client = BackupClient::of("NX Bridge test of nobody");
    assert_eq!(client.saves(Fingerprint([1; 32])), Err(SaveProblem::NotRunning));
}

#[test]
fn changed_saves_are_backed_up_automatically() {
    let setup = Setup::new(true);
    setup.run("automatic", |client, _| {
        // Not without being wanted.
        setup.wait_for_backups(0);
        setup.settings.set_automatic(setup.id, true).unwrap();
        setup.wait_for_backups(1);
        let change = |running: Vec<u64>| {
            let mut saves = setup.saves.lock().unwrap();
            saves.saves[0].revision += 1;
            saves.running = running;
        };
        // Another title does not matter.
        change(vec![GAME + 0x1_0000]);
        setup.wait_for_backups(2);
        // The title itself has to end first.
        change(vec![GAME]);
        setup.wait_for_backups(2);
        assert_eq!(client.automatic(setup.id), Ok(()));
        setup.saves.lock().unwrap().running.clear();
        setup.wait_for_backups(3);
        // One that the user asked for counts, and stays one.
        setup.settings.set_automatic(setup.id, false).unwrap();
        change(Vec::new());
        client.back_up(setup.id, &SAVE, |_, _| true).unwrap();
        setup.settings.set_automatic(setup.id, true).unwrap();
        setup.wait_for_backups(4);
        let made = setup.backups().iter().map(|b| check(b).unwrap().is_automatic).collect::<Vec<_>>();
        assert_eq!(made.iter().filter(|a| **a).count(), 3);
        // Waiting for the title to end is no failure.
        let event = |is_automatic| Event::BackedUp { save: SAVE, is_automatic };
        assert_eq!(setup.events(), [true, true, true, false].map(event));
    });
}

#[test]
fn only_automatic_backups_make_room() {
    let setup = Setup::new(true);
    setup.run("generations", |client, _| {
        client.back_up(setup.id, &SAVE, |_, _| true).unwrap();
        let own = setup.backups().remove(0);
        setup.settings.set_automatic(setup.id, true).unwrap();
        for n in 1..=KEPT + 3 {
            let revision = {
                let mut saves = setup.saves.lock().unwrap();
                saves.saves[0].revision += 1;
                saves.saves[0].revision
            };
            let start = Instant::now();
            loop {
                let list = Folders::new(setup.dir.path().join("backups")).list().unwrap();
                assert!(list.len() > (n - 1).min(KEPT), "one was deleted too early");
                if list.iter().any(|b| b.content.as_ref().is_ok_and(|m| m.revision == Some(revision))) {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(5));
            }
        }
        setup.wait_for_backups(1 + KEPT);
        assert!(!check(&own).unwrap().is_automatic);
        assert_eq!(client.automatic(setup.id), Ok(()));
    });
}

#[test]
fn a_damaged_backup_does_not_count() {
    let setup = Setup::new(true);
    setup.settings.set_automatic(setup.id, true).unwrap();
    setup.run("damaged", |client, _| {
        setup.wait_for_backups(1);
        let first = setup.backups().remove(0);
        fs::write(first.join("files/セーブ"), b"x").unwrap();
        setup.wait_for_backups(2);
        assert!(check(&first).is_err());
        assert_eq!(setup.backups().iter().filter(|b| check(b).is_ok()).count(), 1);
        assert_eq!(client.automatic(setup.id), Ok(()));

        let run = |folder: &str| {
            let exe = env!("CARGO_BIN_EXE_nxbridge");
            let output = std::process::Command::new(exe).args(["check-backups", folder]).output().unwrap();
            (output.status.success(), String::from_utf8(output.stdout).unwrap())
        };
        let root = setup.dir.path().join("backups");
        let (is_sound, text) = run(root.to_str().unwrap());
        assert!(!is_sound && text.ends_with("total\tsound 1\tdamaged 1\tunfinished 0\n"), "{text}");
        assert!(!text.contains("セーブ"), "{text}");
        fs::remove_dir_all(&first).unwrap();
        let (is_sound, text) = run(root.to_str().unwrap());
        assert!(is_sound && text.ends_with("total\tsound 1\tdamaged 0\tunfinished 0\n"), "{text}");
        assert!(!run(root.join("none").to_str().unwrap()).0);
    });
}

/// Another system can be at the same place, with the same number for its last
/// change.
#[test]
fn systems_on_the_sd_card_are_compared_after_each_start() {
    let setup = Setup::new(true);
    {
        let mut saves = setup.saves.lock().unwrap();
        (saves.is_emummc, saves.emummc_id, saves.run) = (true, Some(5), 1);
    }
    setup.settings.set_automatic(setup.id, true).unwrap();
    setup.run("systems", |client, _| {
        setup.wait_for_backups(1);
        let opened = setup.saves.lock().unwrap().calls;
        thread::sleep(5 * PACE.all);
        assert_eq!(setup.saves.lock().unwrap().calls, opened, "it was read again without need");
        // Started again, and the same as before.
        setup.saves.lock().unwrap().run = 2;
        let start = Instant::now();
        while setup.saves.lock().unwrap().calls == opened {
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(5));
        }
        // Waits until it was compared, as starting again would interrupt that.
        client.saves(setup.id).unwrap();
        setup.wait_for_backups(1);
        // Started again as another one.
        {
            let mut saves = setup.saves.lock().unwrap();
            fs::write(saves.saves[0].folder.join("セーブ"), b"of a copy").unwrap();
            saves.run = 3;
        }
        setup.wait_for_backups(2);
        // Nothing is deleted.
        for _ in 0..KEPT {
            let count = setup.backups().len();
            setup.saves.lock().unwrap().saves[0].revision += 1;
            let start = Instant::now();
            while Folders::new(setup.dir.path().join("backups")).list().unwrap().len() == count {
                assert!(start.elapsed() < Duration::from_secs(20));
                thread::sleep(Duration::from_millis(5));
            }
        }
        setup.wait_for_backups(2 + KEPT);
        assert_eq!(client.automatic(setup.id), Ok(()));
        // Those that turned out to be needless do not count.
        let event = Event::BackedUp { save: SAVE, is_automatic: true };
        assert_eq!(setup.events(), vec![event; 2 + KEPT]);
    });
}

#[test]
fn unknown_systems_are_not_backed_up_automatically() {
    let setup = Setup::new(true);
    setup.saves.lock().unwrap().is_emummc = true;
    setup.settings.set_automatic(setup.id, true).unwrap();
    setup.run("unknown", |client, _| {
        setup.wait_for_backups(0);
        client.back_up(setup.id, &SAVE, |_, _| true).unwrap();
        setup.wait_for_backups(1);
    });
}

#[test]
fn failures_of_automatic_backups_are_told() {
    let setup = Setup::new(true);
    // A file is where the folder should be.
    let folder = setup.dir.path().join("backups");
    fs::write(&folder, "").unwrap();
    setup.settings.set_automatic(setup.id, true).unwrap();
    setup.run("trouble", |client, _| {
        let start = Instant::now();
        while client.automatic(setup.id).is_ok() {
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(5));
        }
        // It is tried again and again, but told once.
        thread::sleep(5 * PACE.all);
        let events = setup.events();
        assert!(matches!(events[..], [Event::Failed { save: None, .. }]), "{events:?}");
        fs::remove_file(&folder).unwrap();
        setup.wait_for_backups(1);
        assert_eq!(client.automatic(setup.id), Ok(()));
    });
}

#[cfg(feature = "writing")]
#[test]
fn trash_is_listed_restored_and_deleted() {
    use nxbridge_core::Store;
    use nxbridge_core::tls::TlsConnector;
    use nxbridge_core::{Remote, Subject, once};

    let setup = Setup::new(false);
    let sd = setup.dir.path().join("sd");
    let identity = setup.settings.identity().unwrap();
    let connector = TlsConnector::new(setup.addr, setup.id, &identity, Duration::from_secs(20)).unwrap();
    // Deleted before the program with the drive connects.
    let mut before = nxbridge_core::Client::new(connector);
    before.reconnect().unwrap();
    let mut trash = |path: &str| {
        let what = Subject::File(before.stat(path).unwrap().version);
        once(&mut before, 1, |c, ticket| c.trash(ticket, path, what)).unwrap()
    };
    trash("/hello.txt");
    fs::write(sd.join("ゲーム 1.txt"), b"other").unwrap();
    trash("/ゲーム 1.txt");
    drop(before);
    setup.run("trash", |client, _| {
        let id = setup.id;
        let items = client.trash(id).unwrap();
        let find = |path: &str| items.iter().find(|i| i.path.as_deref() == Some(path)).unwrap().id;
        assert_eq!(items.len(), 2);
        assert_eq!(client.restore(id, 12345, "/x"), Err(SaveProblem::NotFound));

        // What took the place is kept.
        fs::write(sd.join("hello.txt"), b"new").unwrap();
        assert_eq!(client.restore(id, find("/hello.txt"), "/hello.txt"), Err(SaveProblem::Exists));
        assert_eq!(fs::read(sd.join("hello.txt")).unwrap(), b"new");
        client.restore(id, find("/hello.txt"), "/restored hello.txt").unwrap();
        assert_eq!(fs::read(sd.join("restored hello.txt")).unwrap(), b"hello");

        client.purge(id, find("/ゲーム 1.txt")).unwrap();
        assert_eq!(client.trash(id), Ok(Vec::new()));
        assert_eq!(client.purge(id, find("/ゲーム 1.txt")), Err(SaveProblem::NotFound));
    });
}
