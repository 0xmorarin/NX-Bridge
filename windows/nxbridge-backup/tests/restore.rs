//! Restores into a save in memory that keeps changes only when they are
//! committed. That a console does the same is assumed here, not shown.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use nxbridge_backup::{
    BackupError, Environment, Folders, Kind, Opened, Options, RestoreError, Restored, Room, Save, SaveSource,
    SaveTarget, check,
};
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{Digest, Entry, Meta, Page, Remote, RemoteError, Volume};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

const SAVE: Save = Save {
    console: Fingerprint([0xa5; 32]),
    environment: Environment::SysMmc,
    title: 0x0100_0000_0001_0000,
    kind: Kind::Account,
    user: 1,
    index: 0,
};
const BLOCK: u64 = 16 * 1024;

type Items = BTreeMap<String, Option<Vec<u8>>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    /// The connection is lost, and comes back when asked for.
    Cut,
    /// It never comes back.
    CutForGood,
    /// The user starts the title, which writes its save.
    TitleStarts,
    /// The request is refused.
    Fails,
    /// The console does what it was asked for, but the answer is lost.
    AnswerLost,
    /// The console does it, but says that it failed.
    FailsLate,
    /// The console starts again.
    Restarts,
    /// A byte arrives wrong.
    Damages,
    /// The title ran for a moment and wrote its save.
    SaveChanges,
}

struct Console {
    kept: Items,
    /// With changes that are not committed.
    open: Option<Items>,
    save: Save,
    run: u64,
    revision: Option<u64>,
    room: Room,
    calls: usize,
    event: Option<(usize, Event)>,
    is_running: bool,
    is_connected: bool,
    is_gone: bool,
    answer_lost: bool,
    fails_late: bool,
    damages: bool,
    commits: usize,
    /// New sessions cannot be started any more once changes were to be kept, and
    /// the one with the changes still answers.
    is_stuck: bool,
    reopened: usize,
}

impl Console {
    fn new(items: &Items) -> Self {
        Self {
            kept: items.clone(),
            open: None,
            save: SAVE,
            run: 1,
            revision: Some(1),
            room: Room { total: 100 * BLOCK, step: 60 * BLOCK, block: BLOCK, is_exclusive: true },
            calls: 0,
            event: None,
            is_running: false,
            is_connected: true,
            is_gone: false,
            answer_lost: false,
            fails_late: false,
            damages: false,
            commits: 0,
            is_stuck: false,
            reopened: 0,
        }
    }

    fn call(&mut self) -> Result<(), RemoteError> {
        self.calls += 1;
        if let Some((at, event)) = self.event
            && at == self.calls
        {
            match event {
                Event::Cut => self.is_connected = false,
                Event::CutForGood => (self.is_connected, self.is_gone) = (false, true),
                Event::TitleStarts => {
                    self.open = None;
                    self.is_running = true;
                }
                Event::Fails => return Err(RemoteError::Failed("test".into())),
                Event::AnswerLost => self.answer_lost = true,
                Event::FailsLate => self.fails_late = true,
                Event::Restarts => {
                    self.open = None;
                    self.run += 1;
                }
                Event::Damages => self.damages = true,
                Event::SaveChanges => {
                    self.open = None;
                    self.kept = changed();
                    self.revision = Some(50);
                }
            }
        }
        if !self.is_connected {
            self.open = None;
            return Err(RemoteError::Disconnected);
        }
        if self.is_running { Err(RemoteError::Busy) } else { Ok(()) }
    }

    fn answer<T>(&mut self, value: T) -> Result<T, RemoteError> {
        if std::mem::take(&mut self.answer_lost) {
            self.is_connected = false;
            self.open = None;
            return Err(RemoteError::Disconnected);
        }
        if std::mem::take(&mut self.fails_late) {
            return Err(RemoteError::Failed("test".into()));
        }
        Ok(value)
    }

    fn is_as_expected(&self, expected: &Opened) -> Result<(), RemoteError> {
        let now = Opened { save: self.save, run: self.run, revision: self.revision.unwrap() };
        if now == *expected { Ok(()) } else { Err(RemoteError::Changed) }
    }

    fn items(&self) -> &Items {
        self.open.as_ref().unwrap_or(&self.kept)
    }

    fn changing(&mut self) -> Result<&mut Items, RemoteError> {
        self.call()?;
        self.open.as_mut().ok_or(RemoteError::Failed("not open for changes".into()))
    }

    fn meta(&self, path: &str) -> Result<Meta, RemoteError> {
        let data = self.items().get(path).ok_or(RemoteError::NotFound)?;
        Ok(Meta { len: data.as_ref().map_or(0, |d| d.len() as u64), version: 0, modified: 0 })
    }
}

impl Remote for Console {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.call()?;
        let meta = self.meta(path)?;
        self.answer(meta)
    }

    fn read_at(
        &mut self,
        path: &str,
        _version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.call()?;
        let data = self.items().get(path).and_then(Option::as_ref).ok_or(RemoteError::NotFound)?;
        let rest = &data[(offset as usize).min(data.len())..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.answer(n)
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        unimplemented!()
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        self.call()?;
        let prefix = if path == "/" { "/".into() } else { format!("{path}/") };
        let inside = |p: &&String| p.strip_prefix(&prefix).is_some_and(|name| !name.contains('/'));
        let all: Vec<_> = self.items().keys().filter(inside).collect();
        let entry = |p: &&String| Entry {
            name: p[prefix.len()..].into(),
            is_dir: self.items()[*p].is_none(),
            meta: self.meta(p).unwrap(),
        };
        let entries = all.iter().skip(first as usize).take(3).map(entry).collect();
        let page = Page { total: all.len() as u32, entries };
        self.answer(page)
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.open = None;
        self.is_connected = !self.is_gone;
        if self.is_connected { Ok(()) } else { Err(RemoteError::Disconnected) }
    }
}

impl SaveSource for Console {
    fn revision(&mut self) -> Result<Option<u64>, RemoteError> {
        self.call()?;
        let revision = self.revision;
        self.answer(revision)
    }
}

impl SaveTarget for Console {
    fn opened(&mut self) -> Result<Opened, RemoteError> {
        self.call()?;
        let revision = self.revision.unwrap();
        self.answer(Opened { save: self.save, run: self.run, revision })
    }

    fn reopen(&mut self) -> Result<(), RemoteError> {
        if self.is_stuck && self.open.is_some() {
            return Err(RemoteError::Failed("stuck".into()));
        }
        self.open = None;
        self.is_connected = !self.is_gone;
        self.call()?;
        self.reopened += 1;
        self.answer(())
    }

    fn begin(&mut self, expected: &Opened) -> Result<Room, RemoteError> {
        self.call()?;
        self.is_as_expected(expected)?;
        self.open = Some(self.kept.clone());
        let room = self.room;
        self.answer(room)
    }

    fn remove(&mut self, path: &str) -> Result<(), RemoteError> {
        let items = self.changing()?;
        let inside = format!("{path}/");
        assert!(!items.keys().any(|p| p.starts_with(&inside)), "{path} is not empty");
        items.remove(path).ok_or(RemoteError::NotFound)?;
        self.answer(())
    }

    fn make_folder(&mut self, path: &str) -> Result<(), RemoteError> {
        let items = self.changing()?;
        assert!(items.insert(path.into(), None).is_none());
        self.answer(())
    }

    fn make_file(&mut self, path: &str, len: u64) -> Result<(), RemoteError> {
        let items = self.changing()?;
        let parent = path.rsplit_once('/').unwrap().0;
        assert!(parent.is_empty() || items.get(parent) == Some(&None), "no folder for {path}");
        assert!(items.insert(path.into(), Some(vec![0; len as usize])).is_none());
        self.answer(())
    }

    fn write_at(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), RemoteError> {
        self.changing()?;
        let damages = std::mem::take(&mut self.damages);
        let file = self.open.as_mut().unwrap().get_mut(path).unwrap().as_mut().unwrap();
        let place = &mut file[offset as usize..][..data.len()];
        place.copy_from_slice(data);
        if damages {
            place[0] ^= 1;
        }
        self.answer(())
    }

    fn digest(&mut self, path: &str) -> Result<Digest, RemoteError> {
        self.call()?;
        let data = self.items().get(path).and_then(Option::as_ref).ok_or(RemoteError::NotFound)?;
        let digest = Sha256::digest(data).into();
        self.answer(digest)
    }

    fn commit(&mut self, expected: &Opened) -> Result<(), RemoteError> {
        self.call()?;
        self.is_as_expected(expected)?;
        if self.is_stuck {
            return Err(RemoteError::Failed("stuck".into()));
        }
        self.kept = self.open.take().ok_or(RemoteError::Failed("not open for changes".into()))?;
        self.revision = self.revision.map(|r| r + 1);
        self.commits += 1;
        self.answer(())
    }

    fn abort(&mut self) {
        self.open = None;
    }
}

fn items(list: &[(&str, Option<&[u8]>)]) -> Items {
    list.iter().map(|(path, data)| ((*path).into(), data.map(<[u8]>::to_vec))).collect()
}

fn old() -> Items {
    items(&[
        ("/save.dat", Some(&[1; 70_000])),
        ("/same", Some(b"same")),
        ("/slot1", None),
        ("/slot1/セーブ", Some(b"first")),
        ("/slot1/deep", None),
        ("/slot1/deep/x", Some(b"")),
        ("/turns", Some(b"a file here")),
    ])
}

fn new() -> Items {
    items(&[
        ("/save.dat", Some(&[2; 50_000])),
        ("/same", Some(b"same")),
        ("/slot2", None),
        ("/slot2/other", Some(b"second")),
        ("/turns", None),
        ("/turns/into", Some(b"a folder")),
        ("/con", Some(b"device")),
    ])
}

fn changed() -> Items {
    let mut items = new();
    items.insert("/save.dat".into(), Some(b"progress of the player".to_vec()));
    items
}

fn options() -> Options {
    let mut options = Options::default();
    options.transfer.max_retries = 1;
    options
}

struct Setup {
    _dir: TempDir,
    folders: Folders,
    /// A backup of the old content. The save has the new one.
    backup: PathBuf,
}

fn setup() -> Setup {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let backup = folders.create(SAVE, &mut Console::new(&old()), options(), |_, _| true).unwrap().0;
    Setup { _dir: dir, folders, backup }
}

impl Setup {
    fn restore(&self, console: &mut Console) -> Result<Restored, RestoreError> {
        self.folders.restore(SAVE, console, &self.backup, true, options(), |_, _| true)
    }

    /// Whether there is a good backup of this content other than the first one.
    fn has_backup_of(&self, wanted: &Items) -> bool {
        let others = self.folders.list().unwrap().into_iter().filter(|b| b.folder != self.backup);
        others.into_iter().any(|b| stored(&b.folder) == *wanted)
    }

    fn remove_others(&self) {
        for b in self.folders.list().unwrap() {
            if b.folder != self.backup {
                fs::remove_dir_all(b.folder).unwrap();
            }
        }
    }
}

fn stored(folder: &Path) -> Items {
    let manifest = check(folder).unwrap();
    let file = |f: &nxbridge_backup::File| fs::read(folder.join("files").join(&f.stored)).unwrap();
    let files = manifest.files.iter().map(|f| (f.path.clone(), Some(file(f))));
    files.chain(manifest.folders.iter().map(|f| (f.path.clone(), None))).collect()
}

#[test]
fn the_save_becomes_what_it_was() {
    let s = setup();
    let mut console = Console::new(&new());
    let restored = s.restore(&mut console).unwrap();
    assert!(restored.is_changed && console.commits == 1);
    assert!(console.kept == old());
    let before = restored.before.unwrap();
    assert!(stored(&before) == new());
    // And back again.
    let back = s.folders.restore(SAVE, &mut console, &before, true, options(), |_, _| true).unwrap();
    assert!(back.is_changed && console.kept == new());
}

/// Without a backup before it, what is there is lost, but no other checks are.
#[test]
fn the_backup_before_it_is_a_choice() {
    let s = setup();
    let restore =
        |console: &mut Console| s.folders.restore(SAVE, console, &s.backup, false, options(), |_, _| true);
    let mut console = Console::new(&new());
    assert_eq!(restore(&mut console).unwrap(), Restored { before: None, is_changed: true });
    assert!(console.kept == old() && s.folders.list().unwrap().len() == 1);
    assert_eq!(restore(&mut console).unwrap(), Restored { before: None, is_changed: false });
    assert_eq!(console.commits, 1);

    let mut whole = Console::new(&new());
    restore(&mut whole).unwrap();
    let mut kept = 0;
    for at in 1..=whole.calls {
        let mut console = Console::new(&new());
        console.event = Some((at, Event::SaveChanges));
        let result = restore(&mut console);
        // Only before anything was read of the save it does not matter.
        assert!(result.is_ok() == (console.kept == old()), "at {at}: {result:?}");
        kept += u32::from(console.kept == changed());
    }
    assert!(kept > 5, "{kept}");

    let mut console = Console::new(&new());
    console.save.user += 1;
    assert!(matches!(restore(&mut console), Err(RestoreError::OtherSave)));
    console = Console::new(&new());
    console.is_running = true;
    assert!(matches!(restore(&mut console), Err(RestoreError::Remote(RemoteError::Busy))));
    fs::write(s.backup.join("files/same"), b"sane").unwrap();
    console = Console::new(&new());
    assert!(matches!(restore(&mut console), Err(RestoreError::Damaged(_))));
    assert!(console.kept == new() && console.calls == 0);
}

#[test]
fn nothing_is_written_if_nothing_differs() {
    let s = setup();
    let mut console = Console::new(&old());
    assert!(!s.restore(&mut console).unwrap().is_changed);
    assert_eq!(console.commits, 0);
}

/// Everything that can happen, at each call. Afterwards the save is either as
/// before or as in the backup, and what is reported is true.
#[test]
fn it_is_all_or_nothing() {
    for is_backed_up in [true, false] {
        is_all_or_nothing(is_backed_up);
    }
}

fn is_all_or_nothing(is_backed_up: bool) {
    let restore = |s: &Setup, console: &mut Console| {
        s.folders.restore(SAVE, console, &s.backup, is_backed_up, options(), |_, _| true)
    };
    let mut whole = Console::new(&new());
    restore(&setup(), &mut whole).unwrap();
    let count = |event| {
        let s = setup();
        let (mut unknown, mut damaged) = (0, 0);
        for at in 1..=whole.calls {
            let mut console = Console::new(&new());
            console.event = Some((at, event));
            let result = restore(&s, &mut console);
            let what = format!("{event:?} at {at}: {result:?}");
            let is_restored = console.kept == old();
            assert!(is_restored || console.kept == new(), "{what}");
            assert_eq!(is_restored, console.commits == 1, "{what}");
            // It ends with nothing half done on the console.
            assert!(console.open.is_none(), "{what}");
            if !is_backed_up {
                assert_eq!(s.folders.list().unwrap().len(), 1, "{what}");
            } else if is_restored {
                assert!(s.has_backup_of(&new()), "{what}");
            }
            match &result {
                Ok(restored) => assert!(is_restored && restored.is_changed, "{what}"),
                Err(RestoreError::Unknown { before, .. }) => {
                    unknown += 1;
                    assert_eq!(before.is_some(), is_backed_up, "{what}");
                    assert!(before.as_ref().is_none_or(|b| stored(b) == new()), "{what}");
                }
                Err(e) => {
                    assert!(!is_restored, "{what}");
                    damaged += usize::from(matches!(e, RestoreError::Different));
                }
            }
            s.remove_others();
        }
        (unknown, damaged)
    };
    let events = [
        Event::Cut,
        Event::CutForGood,
        Event::TitleStarts,
        Event::Fails,
        Event::FailsLate,
        Event::AnswerLost,
        Event::Restarts,
        Event::Damages,
    ];
    let counts = std::thread::scope(|scope| {
        let runs = events.map(|event| scope.spawn(move || count(event)));
        runs.map(|run| run.join().unwrap())
    });
    assert!(counts.iter().any(|c| c.0 > 0) && counts.iter().any(|c| c.1 > 0));
}

/// What the title wrote is either still there, or in the backup made before.
#[test]
fn progress_made_meanwhile_is_never_lost() {
    let s = setup();
    let mut whole = Console::new(&new());
    s.restore(&mut whole).unwrap();
    let mut refused = 0;
    for at in 1..=whole.calls {
        s.remove_others();
        let mut console = Console::new(&new());
        console.event = Some((at, Event::SaveChanges));
        let result = s.restore(&mut console);
        let what = format!("at {at}: {result:?}");
        if console.kept == old() {
            assert!(result.is_ok() && s.has_backup_of(&changed()), "{what}");
        } else {
            assert!(console.kept == changed() && result.is_err(), "{what}");
            refused += 1;
        }
    }
    assert!(refused > 0);
}

#[test]
fn a_lost_answer_is_cleared_up() {
    let s = setup();
    let mut whole = Console::new(&new());
    s.restore(&mut whole).unwrap();
    // Reading afterwards takes as many calls each time.
    let commit = (1..whole.calls)
        .find(|at| {
            let mut console = Console::new(&new());
            console.event = Some((*at, Event::CutForGood));
            matches!(s.restore(&mut console), Err(RestoreError::Unknown { .. }))
        })
        .unwrap();
    let run = |event| {
        let mut console = Console::new(&new());
        console.event = Some((commit, event));
        (s.restore(&mut console), console)
    };
    let (result, console) = run(Event::AnswerLost);
    assert!(result.unwrap().is_changed && console.kept == old());
    let (result, console) = run(Event::Cut);
    assert!(matches!(result, Err(RestoreError::Remote(RemoteError::Disconnected))) && console.kept == new());
    let (result, console) = run(Event::Fails);
    assert!(matches!(result, Err(RestoreError::Remote(RemoteError::Failed(_)))) && console.kept == new());
}

#[test]
fn it_can_be_cancelled_until_the_end() {
    let s = setup();
    let mut reports = 0;
    let mut console = Console::new(&new());
    let count = |_, _| {
        reports += 1;
        true
    };
    s.folders.restore(SAVE, &mut console, &s.backup, true, options(), count).unwrap();
    for stop in 1..=reports {
        let mut n = 0;
        let mut console = Console::new(&new());
        let result = s.folders.restore(SAVE, &mut console, &s.backup, true, options(), |_, _| {
            n += 1;
            n != stop
        });
        assert!(matches!(result, Err(RestoreError::Cancelled)), "{stop}: {result:?}");
        assert!(console.kept == new() && console.open.is_none() && console.commits == 0);
    }
}

#[test]
fn other_saves_are_refused_before_anything_happens() {
    let s = setup();
    let others = [
        Save { console: Fingerprint([1; 32]), ..SAVE },
        Save { environment: Environment::EmuMmc(Some(1)), ..SAVE },
        Save { user: 2, ..SAVE },
        Save { title: SAVE.title + 0x2000, ..SAVE },
        Save { kind: Kind::Device, user: 0, ..SAVE },
        Save { index: 1, ..SAVE },
    ];
    for save in others {
        let mut console = Console::new(&new());
        let result = s.folders.restore(save, &mut console, &s.backup, true, options(), |_, _| true);
        assert!(matches!(result, Err(RestoreError::OtherSave)), "{save:?}");
        assert_eq!(console.calls, 0);
    }
    // The same save, but one that cannot be told apart, or is not meant to be restored.
    let unknown = Save { environment: Environment::EmuMmc(None), ..SAVE };
    let caches = [Kind::Bcat, Kind::Cache, Kind::CacheOnSd].map(|kind| Save { kind, user: 0, ..SAVE });
    let copied = Save { environment: Environment::EmuMmc(Some(1)), ..SAVE };
    for save in caches.into_iter().chain([unknown, copied]) {
        let backup = s.folders.create(save, &mut Console::new(&old()), options(), |_, _| true).unwrap().0;
        let mut console = Console::new(&new());
        let result = s.folders.restore(save, &mut console, &backup, true, options(), |_, _| true);
        assert!(matches!(result, Err(RestoreError::Unsupported | RestoreError::UnknownSystem)), "{save:?}");
        assert_eq!(console.calls, 0);
    }
}

#[test]
fn a_damaged_backup_is_refused() {
    let s = setup();
    fs::write(s.backup.join("files").join("same"), "SAME").unwrap();
    let mut console = Console::new(&new());
    assert!(matches!(s.restore(&mut console), Err(RestoreError::Damaged(_))));
    assert_eq!(console.calls, 0);
}

/// The backup is read again while it is sent.
#[test]
fn a_backup_that_is_damaged_meanwhile_is_noticed() {
    for content in [&[1; 70_001][..], &[3; 70_000], b"short"] {
        let s = setup();
        let mut console = Console::new(&new());
        let result = s.folders.restore(SAVE, &mut console, &s.backup, true, options(), |_, _| {
            fs::write(s.backup.join("files").join("save.dat"), content).unwrap();
            true
        });
        // More at the end is not sent, and does not matter.
        assert_eq!(result.is_ok(), content.len() > 70_000, "{result:?}");
        assert!(console.kept == if result.is_ok() { old() } else { new() });
    }
}

#[test]
fn what_does_not_fit_into_one_step_is_refused() {
    let s = setup();
    for (total, step) in [(100, 5), (5, 100)] {
        let mut console = Console::new(&new());
        console.room = Room { total: total * BLOCK, step: step * BLOCK, ..console.room };
        assert!(matches!(s.restore(&mut console), Err(RestoreError::TooLarge { .. })));
        assert!(console.kept == new() && console.open.is_none() && console.commits == 0);
    }
}

#[test]
fn without_a_backup_of_the_present_save_nothing_happens() {
    let s = setup();
    let mut console = Console::new(&new());
    console.is_running = true;
    let result = s.restore(&mut console);
    assert!(matches!(result, Err(RestoreError::Before(BackupError::Remote(RemoteError::Busy)))));

    // Changes after that backup would be lost without notice.
    let mut console = Console::new(&new());
    console.revision = None;
    assert!(matches!(s.restore(&mut console), Err(RestoreError::Before(_))));
    assert!(console.kept == new() && console.commits == 0);
}

#[test]
fn what_is_not_known_is_never_guessed() {
    let s = setup();
    let good = Console::new(&new()).room;
    let bad = [
        Room { total: 0, ..good },
        Room { step: 0, ..good },
        Room { block: 0, ..good },
        Room { block: 1, ..good },
        Room { block: BLOCK + 1, ..good },
        Room { block: 1 << 40, total: 1 << 50, step: 1 << 50, ..good },
        Room { total: 0, step: 0, block: 0, ..good },
    ];
    for room in bad {
        let mut console = Console::new(&new());
        console.room = room;
        assert!(matches!(s.restore(&mut console), Err(RestoreError::UnknownRoom)), "{room:?}");
        assert!(console.kept == new() && console.open.is_none() && console.commits == 0);
    }
    let mut console = Console::new(&new());
    console.room.is_exclusive = false;
    assert!(matches!(s.restore(&mut console), Err(RestoreError::NotExclusive)));
    assert!(console.kept == new() && console.open.is_none() && console.commits == 0);
}

/// The console has another save open than it was asked for.
#[test]
fn another_open_save_is_never_changed() {
    let s = setup();
    let others = [
        Save { environment: Environment::EmuMmc(Some(1)), ..SAVE },
        Save { user: 2, ..SAVE },
        Save { title: 1, ..SAVE },
    ];
    for save in others {
        let mut console = Console::new(&new());
        console.save = save;
        assert!(matches!(s.restore(&mut console), Err(RestoreError::OtherSave)), "{save:?}");
        assert!(console.kept == new() && console.open.is_none() && console.commits == 0);
    }
}

/// The session with the changes still shows them, although they were not kept.
#[test]
fn changes_that_were_not_kept_are_no_success() {
    let s = setup();
    let mut console = Console::new(&new());
    console.is_stuck = true;
    let result = s.restore(&mut console);
    assert!(
        matches!(&result, Err(RestoreError::Unknown { before: Some(before), .. }) if stored(before) == new()),
        "{result:?}"
    );
    assert!(console.kept == new() && console.commits == 0 && console.open.is_none());
}

/// Also after a good answer, the result comes from a session that only reads.
#[test]
fn the_result_comes_from_a_new_session() {
    let s = setup();
    let mut console = Console::new(&new());
    s.restore(&mut console).unwrap();
    assert_eq!(console.reopened, 2);
}

/// The checksum does not protect from those who can write one.
#[test]
fn impossible_paths_are_refused_before_anything_happens() {
    let change = |change: &dyn Fn(&mut nxbridge_backup::Manifest)| {
        let s = setup();
        let mut manifest = check(&s.backup).unwrap();
        change(&mut manifest);
        fs::write(s.backup.join("manifest.txt"), manifest.write()).unwrap();
        assert_eq!(check(&s.backup).unwrap(), manifest);
        let mut console = Console::new(&new());
        let result = s.restore(&mut console);
        assert_eq!(console.calls, 0, "{result:?}");
        assert!(matches!(result, Err(RestoreError::Damaged(_))), "{result:?}");
    };
    let long = format!("/{}", "x".repeat(800));
    let paths = [
        "",
        "same",
        "/",
        "//same",
        "/same/",
        "/../same",
        "/./same",
        "/none/same",
        "/same\0",
        "/slot1/",
        &long,
    ];
    for path in paths {
        change(&|m| m.files.iter_mut().find(|f| f.path == "/same").unwrap().path = path.into());
    }
    // Twice, as files, as folders, and as both. One would hide the other.
    change(&|m| m.files.iter_mut().find(|f| f.path == "/same").unwrap().path = "/save.dat".into());
    change(&|m| m.files.iter_mut().find(|f| f.path == "/same").unwrap().path = "/slot1".into());
    change(&|m| m.folders.iter_mut().find(|f| f.path == "/slot1/deep").unwrap().path = "/slot1".into());
}
