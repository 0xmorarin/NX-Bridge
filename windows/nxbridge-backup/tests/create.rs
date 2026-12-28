use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use nxbridge_backup::{
    BackupError, Damage, Environment, Folders, Kind, Manifest, Options, Save, SaveSource, check,
};
use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{Entry, Meta, Page, Remote, RemoteError, Volume};
use tempfile::TempDir;

const SAVE: Save = Save {
    console: Fingerprint([0xa5; 32]),
    environment: Environment::SysMmc,
    title: 0x0100_0000_0001_0000,
    kind: Kind::Account,
    user: 1,
    index: 0,
};

/// What happens to the save when a call is made.
type Event = Box<dyn FnMut(usize, &mut Source)>;

/// A save in memory. Folders have no content.
#[derive(Default)]
struct Source {
    items: BTreeMap<String, Option<Vec<u8>>>,
    revision: Option<u64>,
    version: u64,
    calls: usize,
    is_connected: bool,
    can_reconnect: bool,
    /// Announces files as longer than they are.
    extra_len: u64,
    on_call: Option<Event>,
}

impl Source {
    fn new(items: &[(&str, Option<&[u8]>)]) -> Self {
        let items = items.iter().map(|(path, data)| ((*path).into(), data.map(<[u8]>::to_vec))).collect();
        Self { items, revision: Some(1), is_connected: true, can_reconnect: true, ..Self::default() }
    }

    fn example() -> Self {
        Self::new(&[
            ("/save.dat", Some(&[7; 300_000])),
            ("/empty", Some(b"")),
            ("/folder", None),
            ("/folder/セーブ", Some(b"abc")),
            ("/folder/none", None),
            ("/A", Some(b"upper")),
            ("/a", Some(b"lower")),
            ("/con", Some(b"device")),
            ("/x:y", Some(b"stream")),
            ("/..\\up", Some(b"outside")),
        ])
    }

    fn call(&mut self) -> Result<(), RemoteError> {
        self.calls += 1;
        if let Some(mut event) = self.on_call.take() {
            event(self.calls, self);
            self.on_call = Some(event);
        }
        if self.is_connected { Ok(()) } else { Err(RemoteError::Disconnected) }
    }

    fn meta(&self, path: &str) -> Result<Meta, RemoteError> {
        let data = self.items.get(path).ok_or(RemoteError::NotFound)?;
        let len = data.as_ref().map_or(0, |d| d.len() as u64 + self.extra_len);
        Ok(Meta { len, version: self.version, modified: 0 })
    }
}

impl Remote for Source {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.call()?;
        self.meta(path)
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.call()?;
        if version != self.version {
            return Err(RemoteError::Changed);
        }
        let data = self.items.get(path).and_then(Option::as_ref).ok_or(RemoteError::NotFound)?;
        let rest = &data[(offset as usize).min(data.len())..];
        let n = rest.len().min(buf.len()).min(100_000);
        buf[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        unimplemented!()
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        self.call()?;
        let prefix = if path == "/" { "/".into() } else { format!("{path}/") };
        let inside = |p: &&String| p.strip_prefix(&prefix).is_some_and(|name| !name.contains('/'));
        let all: Vec<_> = self.items.keys().filter(inside).collect();
        let entry = |p: &&String| Entry {
            name: p[prefix.len()..].into(),
            is_dir: self.items[*p].is_none(),
            meta: self.meta(p).unwrap(),
        };
        // Small pages.
        let entries = all.iter().skip(first as usize).take(2).map(entry).collect();
        Ok(Page { total: all.len() as u32, entries })
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.is_connected = self.can_reconnect;
        if self.is_connected { Ok(()) } else { Err(RemoteError::Disconnected) }
    }
}

impl SaveSource for Source {
    fn revision(&mut self) -> Result<Option<u64>, RemoteError> {
        self.call()?;
        Ok(self.revision)
    }
}

fn options() -> Options {
    let mut options = Options::default();
    options.transfer.max_retries = 1;
    options
}

fn create(folders: &Folders, source: &mut Source) -> Result<(PathBuf, Manifest), BackupError> {
    folders.create(SAVE, source, options(), |_, _| true)
}

/// Everything below a folder, with the content of files.
fn contents(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut waiting = vec![root.to_path_buf()];
    while let Some(folder) = waiting.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                waiting.push(path.clone());
                found.insert(path, None);
            } else {
                let data = fs::read(&path).unwrap();
                found.insert(path, Some(data));
            }
        }
    }
    found
}

fn assert_nothing_new(folders: &Folders, backups: usize) {
    assert_eq!(folders.list().unwrap().len(), backups);
    assert_eq!(contents(&folders.root().join(".incomplete")), BTreeMap::new());
}

#[test]
fn everything_is_stored_and_described() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().join("new").join("backups"));
    let mut source = Source::example();
    let mut last = (0, 0);
    let (folder, manifest) = folders
        .create(SAVE, &mut source, options(), |done, total| {
            last = (done, total);
            true
        })
        .unwrap();
    assert_eq!(manifest.save, SAVE);
    assert_eq!(manifest.revision, Some(1));
    assert_eq!(last, (manifest.len(), manifest.len()));
    assert_eq!(check(&folder).unwrap(), manifest);
    assert_eq!(manifest.files.len() + manifest.folders.len(), source.items.len());
    for f in &manifest.files {
        assert_eq!(Some(fs::read(folder.join("files").join(&f.stored)).unwrap()), source.items[&f.path]);
    }
    for f in &manifest.folders {
        assert!(folder.join("files").join(&f.stored).is_dir());
        assert_eq!(source.items[&f.path], None);
    }
    let backups = folders.list().unwrap();
    assert_eq!(backups.len(), 1);
    assert_eq!(backups[0].folder, folder);
    assert_eq!(backups[0].content.as_ref().unwrap(), &manifest);
    assert_nothing_new(&folders, 1);
}

#[test]
fn an_empty_save_and_an_unknown_revision_are_fine() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut source = Source::new(&[]);
    source.revision = None;
    let (folder, manifest) = create(&folders, &mut source).unwrap();
    assert!(manifest.is_empty() && manifest.revision.is_none());
    assert_eq!(check(&folder).unwrap(), manifest);
}

#[test]
fn older_backups_stay_as_they_are() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut source = Source::example();
    let mut made = Vec::new();
    // Several in the same second.
    for i in 0..4 {
        let before = contents(dir.path());
        source.items.insert("/save.dat".into(), Some(vec![i; 10]));
        made.push(create(&folders, &mut source).unwrap().0);
        let after = contents(dir.path());
        assert!(before.iter().all(|(path, data)| after.get(path) == Some(data)));
    }
    made.sort();
    made.dedup();
    assert_eq!(made.len(), 4);
    assert!(made.iter().all(|folder| check(folder).is_ok()));
    assert_nothing_new(&folders, 4);
}

#[test]
fn consoles_systems_and_users_are_told_apart() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let saves = [
        SAVE,
        Save { console: Fingerprint([1; 32]), ..SAVE },
        Save { environment: Environment::EmuMmc(Some(1)), ..SAVE },
        Save { environment: Environment::EmuMmc(Some(2)), ..SAVE },
        Save { user: 2, ..SAVE },
        Save { kind: Kind::Device, user: 0, ..SAVE },
        Save { title: 5, ..SAVE },
    ];
    for save in saves {
        folders.create(save, &mut Source::example(), options(), |_, _| true).unwrap();
    }
    let found: Vec<_> = folders.list().unwrap().into_iter().map(|b| b.content.unwrap().save).collect();
    assert_eq!(found.len(), saves.len());
    assert!(saves.iter().all(|save| found.contains(save)));
}

/// Cuts the connection at each call in turn.
#[test]
fn a_lost_connection_is_survived_or_leaves_nothing() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut whole = Source::example();
    let expected = create(&folders, &mut whole).unwrap().1;
    for cut in 1..=whole.calls {
        let cutting = |can_reconnect| {
            let mut source = Source::example();
            source.can_reconnect = can_reconnect;
            source.on_call = Some(Box::new(move |n, source| source.is_connected &= n != cut));
            source
        };
        let count = folders.list().unwrap().len();
        let result = create(&folders, &mut cutting(false));
        assert!(matches!(result, Err(BackupError::Remote(RemoteError::Disconnected))), "call {cut}");
        assert_nothing_new(&folders, count);

        let (folder, manifest) = create(&folders, &mut cutting(true)).unwrap();
        assert_eq!(manifest.files, expected.files, "call {cut}");
        fs::remove_dir_all(folder).unwrap();
    }
}

/// Changes the save at each call in turn. What is stored must be from one moment.
#[test]
fn a_save_that_changes_is_read_again() {
    type Change = fn(&mut Source);
    let changes: [Change; 5] = [
        |s| drop(s.items.insert("/save.dat".into(), Some(vec![8; 300_000]))),
        |s| drop(s.items.insert("/new".into(), Some(b"new".to_vec()))),
        |s| drop(s.items.remove("/folder/セーブ")),
        |s| drop(s.items.insert("/empty".into(), Some(b"not".to_vec()))),
        |s| drop(s.items.insert("/save.dat".into(), Some(b"short".to_vec()))),
    ];
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut whole = Source::example();
    create(&folders, &mut whole).unwrap();
    for change in changes {
        for at in 1..=whole.calls {
            let mut source = Source::example();
            source.on_call = Some(Box::new(move |n, source| {
                if n == at {
                    change(source);
                    source.revision = Some(2);
                }
            }));
            let (folder, manifest) = create(&folders, &mut source).unwrap();
            let stored = |path: &str| {
                let f = manifest.files.iter().find(|f| f.path == path)?;
                Some(fs::read(folder.join("files").join(&f.stored)).unwrap())
            };
            // The change comes with the last call at the latest, before it is answered.
            for (path, data) in &source.items {
                assert_eq!(&stored(path), data, "{path} at {at}");
            }
            assert_eq!(manifest.revision, Some(2));
            assert_eq!(manifest.files.len() + manifest.folders.len(), source.items.len());
            fs::remove_dir_all(folder).unwrap();
        }
    }
}

#[test]
fn a_save_that_never_rests_is_given_up() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut source = Source::example();
    source.on_call = Some(Box::new(|n, source| source.revision = Some(n as u64)));
    assert!(matches!(create(&folders, &mut source), Err(BackupError::KeepsChanging)));
    assert_nothing_new(&folders, 0);
}

#[test]
fn it_can_be_cancelled_at_any_time() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut reports = 0;
    let count = |_, _| {
        reports += 1;
        true
    };
    folders.create(SAVE, &mut Source::example(), options(), count).unwrap();
    for stop in 1..=reports {
        let mut n = 0;
        let result = folders.create(SAVE, &mut Source::example(), options(), |_, _| {
            n += 1;
            n != stop
        });
        assert!(matches!(result, Err(BackupError::Cancelled)), "report {stop}");
        assert_eq!(n, stop, "nothing goes on after that");
        assert_nothing_new(&folders, 1);
    }
}

#[test]
fn too_little_space_is_noticed_before_reading() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut source = Source::example();
    // The second one makes the sum overflow.
    for extra in [1 << 50, u64::MAX / 2] {
        source.extra_len = extra;
        let progress = |done, _| {
            assert_eq!(done, 0);
            true
        };
        let result = folders.create(SAVE, &mut source, options(), progress);
        assert!(matches!(result, Err(BackupError::NoSpace)));
        assert_nothing_new(&folders, 0);
    }
}

#[test]
fn impossible_saves_are_refused() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut deep = Source::new(&[]);
    for n in 1..=40 {
        deep.items.insert("/d".repeat(n), None);
    }
    assert!(matches!(create(&folders, &mut deep), Err(BackupError::Unsupported)));
    for name in ["/..", "/."] {
        let mut source = Source::new(&[(name, Some(b"x"))]);
        assert!(matches!(create(&folders, &mut source), Err(BackupError::Unsupported)), "{name}");
    }
    assert_nothing_new(&folders, 0);
}

#[test]
fn damage_is_found() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let (folder, _) = create(&folders, &mut Source::example()).unwrap();
    let files = folder.join("files");
    let original = fs::read(files.join("save.dat")).unwrap();

    let mut changed = original.clone();
    changed[200_000] ^= 1;
    fs::write(files.join("save.dat"), &changed).unwrap();
    assert!(matches!(check(&folder), Err(Damage::Different(p)) if p == "/save.dat"));
    fs::write(files.join("save.dat"), &original[1..]).unwrap();
    assert!(matches!(check(&folder), Err(Damage::Different(_))));
    fs::remove_file(files.join("save.dat")).unwrap();
    assert!(matches!(check(&folder), Err(Damage::Missing(p)) if p == "/save.dat"));
    fs::create_dir(files.join("save.dat")).unwrap();
    assert!(matches!(check(&folder), Err(Damage::Extra(_))));
    fs::remove_dir(files.join("save.dat")).unwrap();
    fs::write(files.join("save.dat"), &original).unwrap();
    check(&folder).unwrap();

    fs::write(files.join("folder").join("more"), b"").unwrap();
    assert!(matches!(check(&folder), Err(Damage::Extra(_))));
    fs::remove_file(files.join("folder").join("more")).unwrap();
    fs::remove_dir(files.join("folder").join("none")).unwrap();
    assert!(matches!(check(&folder), Err(Damage::Missing(p)) if p == "/folder/none"));

    let text = fs::read_to_string(folder.join("manifest.txt")).unwrap();
    fs::write(folder.join("manifest.txt"), text.replace("index 0", "index 1")).unwrap();
    assert!(matches!(check(&folder), Err(Damage::Manifest)));
    // It is still listed, so that the user learns of it.
    assert!(matches!(folders.list().unwrap()[0].content, Err(Damage::Manifest)));
}

/// What a killed program leaves, and what a running one is working on.
#[test]
fn only_interrupted_backups_are_removed() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    create(&folders, &mut Source::example()).unwrap();
    let incomplete = dir.path().join(".incomplete");
    for (name, has_lock) in [("a", true), ("b", false)] {
        fs::create_dir_all(incomplete.join(name).join("files")).unwrap();
        fs::write(incomplete.join(name).join("files").join("x"), b"x").unwrap();
        if has_lock {
            fs::write(incomplete.join(format!("{name}.lock")), b"").unwrap();
        }
    }
    assert_eq!(folders.list().unwrap().len(), 1);
    let mut removed = Vec::new();
    folders
        .create(SAVE, &mut Source::example(), options(), |_, _| {
            removed.push(folders.remove_interrupted().unwrap());
            true
        })
        .unwrap();
    assert_eq!(removed[0], 2);
    assert_eq!(removed.iter().sum::<usize>(), 2);
    assert_nothing_new(&folders, 2);
}

fn junction(from: &Path, to: &Path) {
    let command = ["/c", "mklink", "/j"].map(std::ffi::OsStr::new);
    let status = std::process::Command::new("cmd").args(command).arg(from).arg(to).output().unwrap();
    assert!(status.status.success());
}

/// Links could lead the files to anywhere, or show others as part of a backup.
#[test]
fn links_are_not_followed() {
    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    junction(&dir.path().join("a5".repeat(8)), outside.path());
    assert!(matches!(create(&folders, &mut Source::example()), Err(BackupError::Local(_))));
    assert_eq!(contents(outside.path()), BTreeMap::new());
    assert_nothing_new(&folders, 0);

    fs::remove_dir(dir.path().join("a5".repeat(8))).unwrap();
    let (folder, _) = create(&folders, &mut Source::example()).unwrap();
    let none = folder.join("files").join("folder").join("none");
    fs::remove_dir(&none).unwrap();
    junction(&none, outside.path());
    assert!(matches!(check(&folder), Err(Damage::Extra(_))));
}

#[test]
fn only_old_automatic_backups_of_the_same_save_are_deleted() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let make = |save: Save, is_automatic| {
        let options = Options { is_automatic, ..options() };
        folders.create(save, &mut Source::new(&[("/a", Some(b"x"))]), options, |_, _| true).unwrap().0
    };
    let other_system = Save { environment: Environment::EmuMmc(Some(1)), ..SAVE };
    let unknown_system = Save { environment: Environment::EmuMmc(None), ..SAVE };
    let mut stay = vec![make(SAVE, false)];
    let mut old: Vec<_> = (0..5).map(|_| make(SAVE, true)).collect();
    for save in [other_system, unknown_system, Save { user: 2, ..SAVE }, Save { title: 1, ..SAVE }] {
        stay.extend([make(save, true), make(save, true)]);
    }
    let damaged = make(SAVE, true);
    fs::write(damaged.join("manifest.txt"), "x").unwrap();
    stay.push(damaged);

    // This one is kept although it is not the last.
    let newest = old.remove(1);
    assert_eq!(folders.of_save(&SAVE).unwrap().len(), 6);
    assert_eq!(folders.thin(&SAVE, 3, &newest).unwrap(), 2);
    assert_eq!(folders.thin(&SAVE, 3, &newest).unwrap(), 0);
    assert_eq!(folders.of_save(&SAVE).unwrap().len(), 4);
    assert!(newest.exists() && old[2].exists() && old[3].exists());
    assert_eq!(folders.thin(&SAVE, 0, &newest).unwrap(), 2);
    assert!(newest.exists() && stay.iter().all(|f| f.exists()));

    // An unknown system may be a different one each time.
    assert!(folders.of_save(&unknown_system).unwrap().is_empty());
    assert!(folders.thin(&unknown_system, 1, &newest).is_err());
    assert_eq!(fs::read_dir(dir.path().join(".incomplete")).unwrap().count(), 0);
}

#[test]
fn a_backup_in_use_is_not_deleted_partly() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let (backup, _) = folders.create(SAVE, &mut Source::example(), options(), |_, _| true).unwrap();
    let file = fs::File::open(backup.join("manifest.txt")).unwrap();
    assert!(folders.delete(&backup).is_err());
    check(&backup).unwrap();
    drop(file);
    folders.delete(&backup).unwrap();
    assert!(folders.list().unwrap().is_empty());
}

/// Makes automatic backups, the oldest first.
fn make_automatic(folders: &Folders, save: Save, count: usize) -> Vec<PathBuf> {
    let options = Options { is_automatic: true, ..options() };
    let mut source = Source::new(&[("/a", Some(b"x"))]);
    (0..count).map(|_| folders.create(save, &mut source, options, |_, _| true).unwrap().0).collect()
}

/// Puts a backup there as a version before automatic backups made it.
fn put_old(folders: &Folders, name: &str, manifest: &str) -> PathBuf {
    let folder = folders.root().join("a5".repeat(8)).join("0100000000010000").join(name);
    fs::create_dir_all(folder.join("files/folder")).unwrap();
    fs::write(folder.join("manifest.txt"), manifest).unwrap();
    fs::write(folder.join("files/save.dat"), b"progress").unwrap();
    fs::write(folder.join("files/%1"), b"device").unwrap();
    fs::write(folder.join("files/folder/セーブ"), b"abc").unwrap();
    folder
}

/// The descriptions were written by those versions.
#[test]
fn backups_of_earlier_versions_are_kept_and_understood() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let place = Environment::EmuMmc(Some(0x1234));
    let old = [
        ("1", include_str!("old/sysmmc.txt"), Environment::SysMmc),
        // Its number could be that of another one as well.
        ("2", include_str!("old/emummc-number.txt"), Environment::EmuMmc(None)),
        ("3", include_str!("old/emummc-place.txt"), place),
    ];
    let put = old.map(|(name, manifest, _)| put_old(&folders, name, manifest));
    let before = put.each_ref().map(|folder| contents(folder));

    let list = folders.list().unwrap();
    assert_eq!(list.len(), 3);
    for (folder, (_, _, environment)) in put.iter().zip(old) {
        let manifest = check(folder).unwrap();
        assert_eq!(manifest.save, Save { environment, ..SAVE });
        assert_eq!((manifest.created, manifest.revision), (1_798_469_795, Some(0x1234)));
        assert!(!manifest.is_automatic, "nobody knows");
        assert_eq!(manifest.folders[0].path, "/folder");
        let files: Vec<_> = manifest.files.iter().map(|f| (&*f.path, &*f.stored, f.len)).collect();
        assert_eq!(
            files,
            [("/con", "%1", 6), ("/save.dat", "save.dat", 8), ("/folder/セーブ", "folder/セーブ", 3)]
        );
        assert!(list.iter().any(|b| b.folder == *folder && *b.content.as_ref().unwrap() == manifest));
    }

    // They are neither counted nor deleted, and nothing rewrites them.
    for (environment, deleted) in [(Environment::SysMmc, 2), (place, 0)] {
        let save = Save { environment, ..SAVE };
        assert_eq!(folders.of_save(&save).unwrap().len(), 1);
        let new = make_automatic(&folders, save, 3);
        assert_eq!(folders.thin(&save, 1, &new[2]).unwrap(), deleted);
    }
    assert_eq!(folders.remove_interrupted().unwrap(), 0);
    assert_eq!(put.each_ref().map(|folder| contents(folder)), before);

    // They can still be damaged, and what they lack does not excuse the new ones.
    fs::write(put[0].join("files/save.dat"), b"progresz").unwrap();
    assert!(matches!(check(&put[0]), Err(Damage::Different(path)) if path == "/save.dat"));
    for (_, manifest, _) in old {
        assert!(Manifest::read(&manifest.replacen("index 0", "index 1", 1)).is_none());
    }
}

#[test]
fn nothing_is_deleted_without_the_new_backup() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let made = make_automatic(&folders, SAVE, 4);
    let before = contents(dir.path());
    assert!(folders.thin(&SAVE, 1, &dir.path().join("none")).is_err());
    assert_eq!(contents(dir.path()), before);
    let manifest = fs::read_to_string(made[3].join("manifest.txt")).unwrap();
    fs::write(made[3].join("manifest.txt"), &manifest[1..]).unwrap();
    assert!(folders.thin(&SAVE, 1, &made[3]).is_err());
    assert!(made.iter().all(|f| f.exists()));
    // Nor by a backup that fails.
    let mut full = Source::new(&[("/a", Some(b"x"))]);
    full.extra_len = 1 << 60;
    assert!(matches!(create(&folders, &mut full), Err(BackupError::NoSpace)));
    assert!(made.iter().all(|f| f.exists()));
}

#[test]
fn a_backup_that_cannot_be_deleted_stays_whole() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let made = make_automatic(&folders, SAVE, 4);
    let file = fs::File::open(made[1].join("files/a")).unwrap();
    assert!(folders.thin(&SAVE, 1, &made[3]).is_err());
    check(&made[1]).unwrap();
    assert_eq!(made.iter().map(|f| f.exists()).collect::<Vec<_>>(), [false, true, false, true]);
    drop(file);
    assert_eq!(folders.thin(&SAVE, 1, &made[3]).unwrap(), 1);
}

#[test]
fn several_programs_can_delete_at_the_same_time() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let made = make_automatic(&folders, SAVE, 24);
    let newest = made.last().unwrap();
    let count: usize = std::thread::scope(|scope| {
        let threads: Vec<_> =
            (0..4).map(|_| scope.spawn(|| folders.thin(&SAVE, 4, newest).unwrap())).collect();
        threads.into_iter().map(|t| t.join().unwrap()).sum()
    });
    // Windows can let two of them take the same one.
    assert!(count >= 20);
    // Then what one of them leaves is deleted later.
    folders.remove_interrupted().unwrap();
    let left: Vec<_> = folders.of_save(&SAVE).unwrap();
    assert!(left.len() == 4 && left.iter().all(|(folder, _)| check(folder).is_ok()) && newest.exists());
    assert_eq!(fs::read_dir(dir.path().join(".incomplete")).unwrap().count(), 0);
}

#[test]
fn deleting_does_not_reach_through_links() {
    let (dir, outside) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let folders = Folders::new(dir.path().into());
    let elsewhere = Folders::new(outside.path().into());
    let theirs = make_automatic(&elsewhere, SAVE, 3);
    let title = theirs[0].parent().unwrap();
    let console = title.parent().unwrap();
    let before = contents(outside.path());

    // The folder of the console, that of the title, and a backup.
    let (console_name, title_name) = (console.file_name().unwrap(), title.file_name().unwrap());
    junction(&dir.path().join(console_name), console);
    assert!(folders.of_save(&SAVE).unwrap().is_empty() && folders.list().unwrap().is_empty());
    fs::remove_dir(dir.path().join(console_name)).unwrap();
    fs::create_dir(dir.path().join(console_name)).unwrap();
    let place = dir.path().join(console_name).join(title_name);
    junction(&place, title);
    assert!(folders.of_save(&SAVE).unwrap().is_empty() && folders.list().unwrap().is_empty());
    fs::remove_dir(&place).unwrap();
    let made = make_automatic(&folders, SAVE, 3);
    junction(&place.join("0"), &theirs[0]);
    // Something in a backup leads out of it.
    junction(&made[0].join("files/link"), &theirs[1]);
    assert_eq!(folders.thin(&SAVE, 1, &made[2]).unwrap(), 2);
    assert!(!made[0].exists() && place.join("0").exists());
    assert_eq!(contents(outside.path()), before);
}

/// The names of folders have only a part of the console's fingerprint.
#[test]
fn consoles_with_similar_fingerprints_are_told_apart() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let mut similar = [0xa5; 32];
    similar[8] = 0;
    let other = Save { console: Fingerprint(similar), ..SAVE };
    let (ours, theirs) = (make_automatic(&folders, SAVE, 3), make_automatic(&folders, other, 3));
    assert_eq!(ours[0].parent(), theirs[0].parent());
    assert_eq!(folders.of_save(&SAVE).unwrap().len(), 3);
    assert_eq!(folders.thin(&SAVE, 1, &ours[2]).unwrap(), 2);
    assert!(theirs.iter().all(|f| check(f).unwrap().save == other));
    assert_eq!(folders.list().unwrap().len(), 4);
}

#[test]
fn nothing_is_deleted_if_the_new_backup_is_damaged() {
    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let made = make_automatic(&folders, SAVE, 4);
    let files = made[3].join("files");
    let assert_refused = || {
        assert!(folders.thin(&SAVE, 1, &made[3]).is_err());
        assert!(made.iter().all(|f| f.exists()));
        let is_any = |_: &Path, _: &Manifest| true;
        assert_eq!(folders.find_sound(&SAVE, is_any).unwrap().as_ref(), Some(&made[2]));
    };
    fs::write(files.join("a"), b"y").unwrap();
    assert_refused();
    fs::remove_file(files.join("a")).unwrap();
    assert_refused();
    fs::remove_dir(&files).unwrap();
    assert_refused();
    // The same content, but somewhere else.
    fs::write(outside.path().join("a"), b"x").unwrap();
    junction(&files, outside.path());
    assert!(matches!(check(&made[3]), Err(Damage::Extra(_))));
    assert_refused();
    fs::remove_dir(&files).unwrap();
    fs::create_dir(&files).unwrap();
    fs::write(files.join("a"), b"x").unwrap();
    assert_eq!(folders.thin(&SAVE, 1, &made[3]).unwrap(), 3);
}

/// It could be a copy, or another one that was started from the same place.
#[test]
fn nothing_is_deleted_of_a_system_on_the_sd_card() {
    let dir = TempDir::new().unwrap();
    let folders = Folders::new(dir.path().into());
    let save = Save { environment: Environment::EmuMmc(Some(1)), ..SAVE };
    let made = make_automatic(&folders, save, 4);
    assert_eq!(folders.thin(&save, 1, &made[3]).unwrap(), 0);
    assert!(made.iter().all(|f| f.exists()));
}

/// Takes the space of the small drive that `NXB_SMALL_DRIVE` names, and no other.
fn fill(path: &Path) {
    use std::io::Write as _;
    let mut file = fs::File::create(path).unwrap();
    let mut size = 1 << 20;
    while size > 0 {
        while file.write_all(&vec![1; size]).is_ok() {}
        size /= 2;
    }
}

#[test]
#[ignore = "needs a small drive of its own"]
fn a_full_drive_keeps_what_is_there() {
    let drive = PathBuf::from(std::env::var_os("NXB_SMALL_DRIVE").expect("NXB_SMALL_DRIVE is set"));
    let dir = TempDir::new_in(&drive).unwrap();
    let folders = Folders::new(dir.path().join("backups"));
    let made = make_automatic(&folders, SAVE, 3);
    let filler = dir.path().join("filler");
    let mut count = 0;
    // At any time after the space was found to be enough.
    for at in 1.. {
        let mut source = Source::new(&[("/a", Some(&[1; 3_000_000])), ("/b", Some(&[2; 3_000_000]))]);
        let filler = filler.clone();
        source.on_call = Some(Box::new(move |call, _| {
            if call == at {
                fill(&filler);
            }
        }));
        let result = create(&folders, &mut source);
        let calls = source.calls;
        let _ = fs::remove_file(dir.path().join("filler"));
        match result {
            Ok((folder, _)) => {
                check(&folder).unwrap();
                folders.delete(&folder).unwrap();
            }
            Err(BackupError::NoSpace) => count += 1,
            Err(e) => panic!("at {at}: {e:?}"),
        }
        assert_nothing_new(&folders, 3);
        assert!(made.iter().all(|f| check(f).is_ok()));
        if calls < at {
            break;
        }
    }
    assert!(count > 10, "{count}");
}
