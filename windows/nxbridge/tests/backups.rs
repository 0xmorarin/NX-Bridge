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
use nxbridge::{BackupClient, BackupService, SaveProblem, Settings, Shared, Timing, keep_connected, pair};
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

        let mut told = Vec::new();
        let folder = client.back_up(setup.id, &SAVE, |done, total| {
            told.push((done, total));
            true
        });
        let folder = folder.unwrap();
        assert!(!told.is_empty() && told.is_sorted(), "{told:?}");
        assert_eq!(setup.backups(), std::slice::from_ref(&folder));
        let manifest = check(&folder).unwrap();
        assert_eq!((manifest.save.console, manifest.save.title), (setup.id, GAME));
        // The drive uses the same connection.
        assert_eq!(drive.stat("/hello.txt").unwrap().len, 5);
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
