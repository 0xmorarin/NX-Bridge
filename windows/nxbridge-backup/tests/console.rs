//! Backs up saves of a simulated console, which runs the console's own code.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use console_sim::{Console, SimSave, SimSaves};
use nxbridge_backup::{BackupError, ConsoleSave, Environment, Folders, Kind, Manifest, Options, Save, check};
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{Client, Connect, Remote, RemoteError, SaveId, Saves, System};
use tempfile::TempDir;

const GAME: u64 = 0x0100_0000_0001_0000;
const OTHER: u64 = 0x0100_0000_0001_2000;
const USER: u128 = 0x1122_3344_5566_7788_99aa_bbcc_ddee_ff00;
const SAVE: SaveId = SaveId { title: GAME, user: USER, kind: Kind::Account, index: 0 };

struct Connector(SocketAddr);

impl Connect for Connector {
    type Stream = TcpStream;
    fn connect(&mut self) -> io::Result<TcpStream> {
        let stream = TcpStream::connect(self.0)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }
}

struct Setup {
    dir: TempDir,
    saves: Arc<Mutex<SimSaves>>,
    client: Client<Connector>,
}

fn write(folder: &Path, files: &[(&str, &[u8])]) {
    for (path, data) in files {
        let path = folder.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
}

fn big() -> Vec<u8> {
    (0..400_000u32).map(|i| (i / 7) as u8).collect()
}

impl Setup {
    fn new() -> Self {
        Self::with(0)
    }

    /// `proven` as in [`SimSaves`].
    fn with(proven: u32) -> Self {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("sd")).unwrap();
        let make = |name: &str, title, user, kind, index| {
            let folder = dir.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            SimSave { title, user, kind, index, folder, revision: 1 }
        };
        let list = vec![
            make("account", GAME, USER, 1, 0),
            make("system", 0, 0, 0, 0),
            make("system-title", 0x0100_0000_0000_1000, USER, 1, 0),
            make("device", GAME, 0, 3, 0),
            make("other", OTHER, USER, 1, 0),
            make("cache", OTHER, 0, 4, 2),
            make("cache-sd", OTHER, 0, 5, 2),
            make("bcat", OTHER, 0, 2, 0),
        ];
        write(
            &list[0].folder,
            &[("main.dat", &big()), ("empty", b""), ("フォルダ/セーブ", b"text"), ("a/b/c", b"deep")],
        );
        fs::create_dir(list[0].folder.join("nothing")).unwrap();
        write(&list[4].folder, &[("x", b"other")]);
        let saves = Arc::new(Mutex::new(SimSaves { saves: list, proven, ..SimSaves::default() }));
        let console = Console::start_with_saves(&dir.path().join("sd"), None, saves.clone()).unwrap();
        let mut client = Client::new(Connector(console.addr));
        client.reconnect().unwrap();
        Self { dir, saves, client }
    }

    fn folders(&self) -> Folders {
        Folders::new(self.dir.path().join("backups"))
    }

    fn back_up(&mut self, id: SaveId) -> Result<Manifest, BackupError> {
        let folders = self.folders();
        let system = self.client.system()?;
        let environment = system.environment;
        let SaveId { title, user, kind, index } = id;
        let save = Save { console: Fingerprint([7; 32]), environment, title, kind, user, index };
        let mut source = ConsoleSave::new(&mut self.client, id, system);
        let (folder, manifest) = folders.create(save, &mut source, Options::default(), |_, _| true)?;
        drop(source);
        assert_eq!(check(&folder).unwrap(), manifest);
        for file in &manifest.files {
            let stored = fs::read(folder.join("files").join(&file.stored)).unwrap();
            assert_eq!(stored.len() as u64, file.len);
        }
        assert!(self.saves.lock().unwrap().open.is_none(), "the save stays open");
        Ok(manifest)
    }

    /// Nothing is left of a backup that failed.
    fn assert_backups(&self, count: usize) {
        let folders = self.folders();
        assert_eq!(folders.list().unwrap().len(), count);
        let incomplete = fs::read_dir(folders.root().join(".incomplete"));
        assert_eq!(incomplete.map_or(0, Iterator::count), 0, "something is left over");
    }
}

fn lens(manifest: &Manifest) -> BTreeMap<&str, u64> {
    manifest.files.iter().map(|f| (f.path.as_str(), f.len)).collect()
}

#[test]
fn a_save_is_backed_up_completely() {
    let mut setup = Setup::new();
    let manifest = setup.back_up(SAVE).unwrap();
    let expected = [("/a/b/c", 4), ("/empty", 0), ("/main.dat", 400_000), ("/フォルダ/セーブ", 4)];
    assert_eq!(lens(&manifest), BTreeMap::from(expected));
    assert!(manifest.folders.iter().any(|f| f.path == "/nothing"));
    assert_eq!((manifest.revision, manifest.save.environment), (Some(1), Environment::SysMmc));
    let main = manifest.files.iter().find(|f| f.path == "/main.dat").unwrap();
    let folder = setup.folders().list().unwrap()[0].folder.clone();
    assert_eq!(fs::read(folder.join("files").join(&main.stored)).unwrap(), big());

    // Each system has backups of its own, also if it is not known which it is.
    for (count, id) in [(2, Some(0x5afe)), (3, Some(u64::MAX)), (4, None), (5, None)] {
        let mut saves = setup.saves.lock().unwrap();
        (saves.is_emummc, saves.emummc_id) = (true, id);
        drop(saves);
        assert_eq!(setup.back_up(SAVE).unwrap().save.environment, Environment::EmuMmc(id));
        setup.assert_backups(count);
    }
}

/// Another system can have the same save with the same number of changes, if one
/// is a copy of the other.
#[test]
fn a_restarted_console_ends_the_backup_at_any_point() {
    for id in [None, Some(7)] {
        for at in 1.. {
            let mut setup = Setup::new();
            let mut saves = setup.saves.lock().unwrap();
            (saves.is_emummc, saves.emummc_id) = (true, id);
            saves.on_call = Some(Box::new(move |n, saves| {
                if n == at {
                    saves.run += 1;
                    saves.slept += 60_000;
                }
            }));
            drop(saves);
            let result = setup.back_up(SAVE);
            if setup.saves.lock().unwrap().run == 0 {
                assert!(result.is_ok() && at > 10);
                break;
            }
            assert!(matches!(result, Err(BackupError::Remote(RemoteError::Failed(_)))), "call {at}");
            setup.assert_backups(0);
        }
    }
}

#[test]
fn unknown_systems_are_never_the_same() {
    let (one, other) = (Environment::EmuMmc(Some(1)), Environment::EmuMmc(Some(2)));
    let unknown = Environment::EmuMmc(None);
    assert!(one.is_same(one) && Environment::SysMmc.is_same(Environment::SysMmc));
    assert!(!one.is_same(other) && !one.is_same(Environment::SysMmc));
    assert!(!unknown.is_same(unknown) && !unknown.is_same(one));
}

#[test]
fn only_saves_of_titles_are_offered() {
    let mut setup = Setup::new();
    let saves = setup.client.saves().unwrap();
    let found: Vec<_> = saves.iter().map(|s| (s.id.title, s.id.kind, s.id.index)).collect();
    let expected = [
        (GAME, Kind::Account, 0),
        (GAME, Kind::Device, 0),
        (OTHER, Kind::Account, 0),
        (OTHER, Kind::Cache, 2),
        (OTHER, Kind::CacheOnSd, 2),
        (OTHER, Kind::Bcat, 0),
    ];
    assert_eq!(found, expected);
    assert_eq!(saves[0].id, SAVE);
    // Asking for one of the others by its id does not help.
    let system = SaveId { title: 0x0100_0000_0000_1000, ..SAVE };
    assert!(matches!(setup.back_up(system), Err(BackupError::Remote(RemoteError::Failed(_)))));
    let missing = SaveId { user: 1, ..SAVE };
    assert!(matches!(setup.back_up(missing), Err(BackupError::Remote(RemoteError::NotFound))));
    assert_eq!(setup.saves.lock().unwrap().opened, 0);
    setup.assert_backups(0);
}

/// Several pages, as a page has room for less than 2000 saves and 5000 files.
#[test]
fn long_listings_are_complete() {
    let mut setup = Setup::new();
    let folder = setup.dir.path().join("other");
    for i in 0..1500 {
        fs::write(folder.join(format!("{i:0>100}")), []).unwrap();
    }
    {
        let mut saves = setup.saves.lock().unwrap();
        let cache = saves.saves[5].clone();
        saves.saves.extend((10..3010).map(|index| SimSave { index, ..cache.clone() }));
    }
    assert_eq!(setup.client.saves().unwrap().len(), 3006);
    assert_eq!(setup.back_up(SaveId { title: OTHER, ..SAVE }).unwrap().files.len(), 1501);
}

#[test]
fn only_the_title_of_the_save_must_not_run() {
    let mut setup = Setup::new();
    setup.saves.lock().unwrap().running = vec![OTHER];
    setup.back_up(SAVE).unwrap();
    let other = SaveId { title: OTHER, ..SAVE };
    assert!(matches!(setup.back_up(other), Err(BackupError::Remote(RemoteError::Busy))));
    // It works as soon as the title has ended.
    setup.saves.lock().unwrap().running = vec![GAME];
    setup.back_up(other).unwrap();
    // Not knowing is no permission.
    setup.saves.lock().unwrap().is_blind = true;
    assert!(matches!(setup.back_up(other), Err(BackupError::Remote(RemoteError::Failed(_)))));
    setup.assert_backups(2);
}

/// Counts the calls that a whole backup takes.
fn calls_of_a_backup() -> u64 {
    let mut setup = Setup::new();
    setup.back_up(SAVE).unwrap();
    let calls = setup.saves.lock().unwrap().calls;
    assert!(calls > 10, "{calls}");
    calls
}

#[test]
fn starting_the_title_ends_the_backup_at_any_point() {
    for at in 1..=calls_of_a_backup() {
        let mut setup = Setup::new();
        setup.saves.lock().unwrap().on_call = Some(Box::new(move |n, saves| {
            if n == at {
                saves.running.push(GAME);
            }
        }));
        let result = setup.back_up(SAVE);
        assert!(matches!(result, Err(BackupError::Remote(RemoteError::Busy))), "call {at}: {result:?}");
        assert!(setup.saves.lock().unwrap().open.is_none(), "call {at}: the title cannot use its save");
        setup.assert_backups(0);
        // Afterwards it works, also on the same connection.
        setup.saves.lock().unwrap().running.clear();
        setup.back_up(SAVE).unwrap();
    }
}

#[test]
fn a_change_of_the_save_starts_over_at_any_point() {
    for at in 1..=calls_of_a_backup() {
        let mut setup = Setup::new();
        setup.saves.lock().unwrap().on_call = Some(Box::new(move |n, saves| {
            if n == at {
                fs::write(saves.saves[0].folder.join("main.dat"), b"new").unwrap();
                saves.saves[0].revision = 2;
            }
        }));
        let manifest = setup.back_up(SAVE).unwrap();
        assert_eq!((lens(&manifest)["/main.dat"], manifest.revision), (3, Some(2)), "call {at}");
        setup.assert_backups(1);
    }
}

#[test]
fn a_save_that_never_rests_is_given_up() {
    let mut setup = Setup::new();
    setup.saves.lock().unwrap().on_call = Some(Box::new(|_, saves| saves.saves[0].revision += 1));
    assert!(matches!(setup.back_up(SAVE), Err(BackupError::KeepsChanging)));
    setup.assert_backups(0);
}

/// The console closes the save when it sleeps. The backup opens it again.
#[test]
fn sleep_starts_over_at_any_point() {
    for at in 1..=calls_of_a_backup() {
        let mut setup = Setup::new();
        setup.saves.lock().unwrap().on_call = Some(Box::new(move |n, saves| {
            if n == at {
                saves.slept += 60_000;
            }
        }));
        let manifest = setup.back_up(SAVE).unwrap();
        assert_eq!(lens(&manifest)["/main.dat"], 400_000, "call {at}");
        setup.assert_backups(1);
    }
}

#[test]
fn a_new_connection_goes_on_with_the_save() {
    let mut setup = Setup::new();
    let revision = setup.client.open_save(&SAVE).unwrap();
    let mut buf = [0; 100];
    assert_eq!(setup.client.read_save("/main.dat", revision, 0, &mut buf), Ok(100));
    setup.client.reconnect().unwrap();
    let system: System = setup.client.system().unwrap();
    let mut source = ConsoleSave::new(&mut setup.client, SAVE, system);
    // The save is closed with the connection it was opened on.
    assert_eq!(source.read_at("/main.dat", revision, 0, &mut buf), Err(RemoteError::Changed));
    source.reconnect().unwrap();
    assert_eq!(source.read_at("/main.dat", revision, 0, &mut buf), Ok(100));
}

#[test]
fn consoles_without_the_module_say_so() {
    let dir = TempDir::new().unwrap();
    let console = Console::start_read_only(dir.path()).unwrap();
    let mut client = Client::new(Connector(console.addr));
    client.reconnect().unwrap();
    assert_eq!(client.system(), Err(RemoteError::NoSaves));
    assert_eq!(client.saves(), Err(RemoteError::NoSaves));
    assert_eq!(client.open_save(&SAVE), Err(RemoteError::NoSaves));
    // The rest is not affected.
    assert!(client.volume().is_ok());
    assert_eq!(client.list_page("/", 0).unwrap().total, 0);
}

#[test]
fn paths_do_not_leave_the_save() {
    let mut setup = Setup::new();
    let revision = setup.client.open_save(&SAVE).unwrap();
    for path in ["/../other/x", "/..", "/a/../../other/x", "other", "", "//", "/a\\..\\x", "/C:/x", "/\0"] {
        let read = setup.client.read_save(path, revision, 0, &mut [0; 10]);
        assert!(matches!(read, Err(RemoteError::Failed(_))), "{path:?}: {read:?}");
        let list = setup.client.save_folder(path, revision);
        assert!(matches!(list, Err(RemoteError::Failed(_))), "{path:?}: {list:?}");
    }
    assert_eq!(setup.saves.lock().unwrap().calls, 0);
}

#[cfg(feature = "restoring")]
mod restoring {
    use nxbridge_backup::{ConsoleTarget, RestoreError, Restored};
    use nxbridge_core::{ChangeSaves, SaveChange};

    use super::*;

    const ALL: u32 = 63;
    type Items = BTreeMap<String, Option<Vec<u8>>>;

    fn read(folder: &Path) -> Items {
        let mut items = Items::new();
        let mut waiting = vec![folder.to_path_buf()];
        while let Some(dir) = waiting.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(folder).unwrap().to_str().unwrap().to_owned();
                items.insert(name, if path.is_dir() { None } else { Some(fs::read(&path).unwrap()) });
                if path.is_dir() {
                    waiting.push(path);
                }
            }
        }
        items
    }

    struct Restoring {
        setup: Setup,
        backup: std::path::PathBuf,
        old: Items,
        now: Items,
    }

    impl Restoring {
        /// A save that was changed after it was backed up.
        fn new(proven: u32) -> Self {
            let mut setup = Setup::with(proven);
            let old = read(&setup.dir.path().join("account"));
            setup.back_up(SAVE).unwrap();
            let backup = setup.folders().list().unwrap()[0].folder.clone();
            let save = setup.dir.path().join("account");
            fs::remove_dir_all(save.join("a")).unwrap();
            write(&save, &[("main.dat", b"newer"), ("a", b"was a folder"), ("more/x", b"")]);
            let mut saves = setup.saves.lock().unwrap();
            saves.saves[0].revision = 2;
            saves.calls = 0;
            drop(saves);
            let now = read(&save);
            assert_ne!(old, now);
            Self { setup, backup, old, now }
        }

        fn restore(&mut self, is_backed_up: bool) -> Result<Restored, RestoreError> {
            let folders = self.setup.folders();
            let system = self.setup.client.system().unwrap();
            let id = Fingerprint([7; 32]);
            let SaveId { title, user, kind, index } = SAVE;
            let save = Save { console: id, environment: system.environment, title, kind, user, index };
            let mut target = ConsoleTarget::new(&mut self.setup.client, id, SAVE, system);
            folders.restore(save, &mut target, &self.backup, is_backed_up, Options::default(), |_, _| true)
        }

        fn found(&self) -> Items {
            read(&self.setup.dir.path().join("account"))
        }

        fn assert_closed(&self) {
            assert!(self.setup.saves.lock().unwrap().open.is_none(), "the save stays open");
            assert!(!self.setup.dir.path().join("account.changed").exists());
        }
    }

    #[test]
    fn a_backup_is_restored_completely() {
        for is_backed_up in [true, false] {
            let mut r = Restoring::new(ALL);
            let restored = r.restore(is_backed_up).unwrap();
            assert_eq!((restored.before.is_some(), restored.is_changed), (is_backed_up, true));
            assert_eq!(r.found(), r.old);
            r.assert_closed();
            r.setup.assert_backups(1 + usize::from(is_backed_up));
            if let Some(before) = restored.before {
                // What was there before can be had back.
                r.backup = before;
                r.restore(false).unwrap();
                assert_eq!(r.found(), r.now);
            }
        }
    }

    #[test]
    fn nothing_is_changed_unless_all_was_shown() {
        for proven in std::iter::once(0).chain((0..6).map(|bit| ALL & !(1 << bit))) {
            let mut r = Restoring::new(proven);
            let result = r.restore(false);
            assert!(matches!(result, Err(RestoreError::Remote(RemoteError::Failed(_)))), "{result:?}");
            assert_eq!(r.found(), r.now);
            assert_eq!(r.setup.saves.lock().unwrap().commits, 0);
            r.assert_closed();
        }
    }

    /// Whatever happens at whichever moment, the save has either all of the backup or
    /// what was in it.
    fn assert_never_in_part(event: fn(&mut SimSaves)) {
        let (mut failed, mut done) = (0, 0);
        for at in 1.. {
            let mut r = Restoring::new(ALL);
            r.setup.saves.lock().unwrap().on_call = Some(Box::new(move |n, saves| {
                if n == at {
                    event(saves);
                }
            }));
            let result = r.restore(false);
            let (calls, commits) = {
                let saves = r.setup.saves.lock().unwrap();
                (saves.calls, saves.commits)
            };
            assert!(commits <= 1);
            assert_eq!(r.found(), if commits == 1 { r.old.clone() } else { r.now.clone() }, "call {at}");
            let is_told = !matches!(result, Ok(_) | Err(RestoreError::Unknown { .. }));
            assert_eq!(is_told, commits == 0, "call {at}: {result:?}");
            r.assert_closed();
            *(if commits == 0 { &mut failed } else { &mut done }) += 1;
            if calls < at {
                break;
            }
        }
        assert!(failed > 10 && done > 1, "{failed} {done}");
    }

    #[test]
    fn starting_the_title_never_leaves_a_part() {
        assert_never_in_part(|s| s.running.push(GAME));
    }

    #[test]
    fn sleep_never_leaves_a_part() {
        assert_never_in_part(|s| s.slept += 60_000);
    }

    #[test]
    fn a_restart_never_leaves_a_part() {
        assert_never_in_part(|s| {
            s.run += 1;
            s.slept += 60_000;
        });
    }

    #[test]
    fn another_change_never_leaves_a_part() {
        assert_never_in_part(|s| s.saves[0].revision += 1);
    }

    /// `event` damages a file between the calls.
    fn assert_never_kept(event: fn(&Path)) {
        let (mut noticed, mut late) = (0, 0);
        for at in 1.. {
            let mut r = Restoring::new(ALL);
            let file = r.setup.dir.path().join("account.changed/main.dat");
            r.setup.saves.lock().unwrap().on_call = Some(Box::new(move |n, _| {
                if n == at && file.is_file() {
                    event(&file);
                }
            }));
            let result = r.restore(false);
            let (calls, commits) = {
                let saves = r.setup.saves.lock().unwrap();
                (saves.calls, saves.commits)
            };
            r.assert_closed();
            if commits == 0 {
                assert!(
                    !matches!(result, Ok(_) | Err(RestoreError::Unknown { .. })),
                    "call {at}: {result:?}"
                );
                assert_eq!(r.found(), r.now, "call {at}");
                noticed += 1;
            } else if r.found() != r.old {
                // After it was compared. At least that is not taken for a success.
                assert!(matches!(result, Err(RestoreError::Unknown { .. })), "call {at}: {result:?}");
                late += 1;
            } else {
                assert!(result.is_ok(), "call {at}: {result:?}");
            }
            if calls < at {
                break;
            }
        }
        assert!(noticed > 1, "{noticed} {late}");
    }

    #[test]
    fn what_was_not_stored_correctly_is_never_kept() {
        assert_never_kept(|file| fs::write(file, b"decay").unwrap());
    }

    #[test]
    fn what_cannot_be_compared_is_never_kept() {
        assert_never_kept(|file| {
            fs::remove_file(file).unwrap();
            fs::create_dir(file).unwrap();
        });
    }

    #[test]
    fn only_the_save_tells_whether_it_was_restored() {
        let mut r = Restoring::new(ALL);
        r.setup.saves.lock().unwrap().fails_late = true;
        assert!(r.restore(false).unwrap().is_changed);
        assert_eq!(r.found(), r.old);
    }

    #[test]
    fn changes_are_lost_with_their_session() {
        let begin = |r: &mut Restoring| {
            r.setup.client.begin_changes(&SAVE, 2).unwrap();
            r.setup.client.change_save(SaveChange::Remove("/main.dat")).unwrap();
        };
        let mut r = Restoring::new(ALL);
        let ends: [fn(&mut Client<Connector>); 6] = [
            |c| c.reconnect().unwrap(),
            |c| c.close_save().unwrap(),
            |c| assert_eq!(c.open_save(&SAVE), Ok(2)),
            |c| assert!(c.begin_changes(&SAVE, 2).is_ok()),
            // Any change that fails.
            |c| assert_eq!(c.change_save(SaveChange::Remove("/missing")), Err(RemoteError::NotFound)),
            |c| assert!(c.change_save(SaveChange::MakeFolder("/../x")).is_err()),
        ];
        for (i, end) in ends.into_iter().enumerate() {
            begin(&mut r);
            end(&mut r.setup.client);
            assert_eq!(r.found(), r.now);
            if i != 3 {
                let late = r.setup.client.change_save(SaveChange::Commit);
                assert_eq!(late, Err(RemoteError::Changed), "{i}");
            }
            r.setup.client.close_save().unwrap();
            assert_eq!(r.found(), r.now);
            r.assert_closed();
        }
        // It is not as expected any more.
        assert_eq!(r.setup.client.begin_changes(&SAVE, 1), Err(RemoteError::Changed));
        r.setup.saves.lock().unwrap().running = vec![GAME];
        assert_eq!(r.setup.client.begin_changes(&SAVE, 2), Err(RemoteError::Busy));
        assert_eq!(r.setup.saves.lock().unwrap().commits, 0);
    }
}
