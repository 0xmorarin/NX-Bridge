//! Another program asks for backups of a simulated console.
#![cfg(windows)]

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use console_sim::{Console, Pairing, SimSave, SimSaves};
use nxbridge::{
    BackupClient, BackupService, Event, SaveProblem, Settings, Shared, Timing, Traffic, keep_connected, pair,
};
use nxbridge_backup::{Environment, Folders, Kind, check};
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{Remote, SaveId};
use tempfile::TempDir;

/// Held while a console runs. Its encryption is not made for several consoles
/// in one process.
static ONE_CONSOLE: Mutex<()> = Mutex::new(());

const GAME: u64 = 0x0100_0000_0001_0000;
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
        let saves = Arc::new(Mutex::new(SimSaves { saves: vec![save], proven: 63, ..SimSaves::default() }));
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
        assert_eq!(setup.events(), [Event::BackedUp { save: SAVE }]);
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
        let failed = |save, why| Event::Failed { save, why };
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
fn all_backups_can_be_checked_at_once() {
    let setup = Setup::new(true);
    setup.run("damaged", |client, _| {
        let [first, _] = [(); 2].map(|()| client.back_up(setup.id, &SAVE, |_, _| true).unwrap());
        fs::write(first.join("files/セーブ"), b"x").unwrap();
        assert!(check(&first).is_err());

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

#[cfg(feature = "restoring")]
#[test]
fn another_program_puts_a_backup_back() {
    let setup = Setup::new(true);
    let file = setup.dir.path().join("save/セーブ");
    let change = |data: &[u8]| {
        fs::write(&file, data).unwrap();
        setup.saves.lock().unwrap().saves[0].revision += 1;
    };
    // The simulated save has room for less than the file that is there otherwise.
    change(&[1; 300_000]);
    setup.run("restore", |client, _| {
        let folder = client.back_up(setup.id, &SAVE, |_, _| true).unwrap();
        let restore = |is_backed_up| {
            let mut told = Vec::new();
            let result =
                client.restore_save(setup.id, &folder, is_backed_up, |done, total| told.push((done, total)));
            assert!(told.is_sorted(), "{told:?}");
            result
        };
        assert_eq!(restore(false), Ok(false));

        change(b"newer");
        let sent = client.traffic(setup.id).unwrap().sent;
        assert_eq!(restore(false), Ok(true));
        assert_eq!(fs::read(&file).unwrap(), [1; 300_000]);
        assert_eq!(client.traffic(setup.id).unwrap().sent, sent + 300_000);
        assert_eq!(setup.backups().len(), 1);

        change(b"newest");
        assert_eq!(restore(true), Ok(true));
        let backups = setup.backups();
        assert_eq!(backups.len(), 2);
        let before = backups.iter().find(|b| **b != folder).unwrap();
        assert_eq!(client.restore_save(setup.id, before, false, |_, _| ()), Ok(true));
        assert_eq!(fs::read(&file).unwrap(), b"newest");

        let same = |why: SaveProblem, folder: &std::path::Path| {
            assert_eq!(client.restore_save(setup.id, folder, true, |_, _| ()), Err(why));
            assert_eq!(fs::read(&file).unwrap(), b"newest");
            assert_eq!(setup.backups().len(), 2);
        };
        let set = |f: fn(&mut SimSaves)| f(&mut setup.saves.lock().unwrap());
        set(|s| s.running = vec![GAME]);
        same(SaveProblem::Running, &folder);
        set(|s| s.running.clear());
        set(|s| s.is_emummc = true);
        same(SaveProblem::OtherSystem, &folder);
        set(|s| s.is_emummc = false);
        // Only what is in the folder for backups.
        same(SaveProblem::Damaged, &setup.dir.path().join("save"));
        fs::write(folder.join("files/セーブ"), b"x").unwrap();
        same(SaveProblem::Damaged, &folder);
    });
    let events = setup.events();
    let count = |event: &Event| events.iter().filter(|e| *e == event).count();
    assert_eq!(count(&Event::Restored { save: SAVE }), 4);
    assert_eq!(count(&Event::NotRestored { save: SAVE, why: SaveProblem::Running }), 1);
}
