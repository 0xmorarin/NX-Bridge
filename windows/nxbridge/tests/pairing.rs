#![cfg(windows)]

use std::fs;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use console_sim::{Console, Pairing};
use nxbridge::{PairError, Settings, pair, remove_others, reset, unpair};
use nxbridge_core::tls::{Fingerprint, TlsConnector};
use nxbridge_core::{Client, Remote};
use tempfile::TempDir;

/// Held while a console runs. Its encryption is not made for several consoles
/// in one process.
static ONE_CONSOLE: Mutex<()> = Mutex::new(());

fn sd_card() -> TempDir {
    let sd = TempDir::new().unwrap();
    fs::create_dir(sd.path().join("atmosphere")).unwrap();
    sd
}

fn computer() -> (TempDir, Settings) {
    let dir = TempDir::new().unwrap();
    let settings = Settings::open_in(dir.path().into()).unwrap();
    (dir, settings)
}

/// Starts a console with the files on its card, as the system module does.
fn start(sd: &TempDir) -> Console {
    let dir = sd.path().join("nxbridge");
    let pairing = Pairing {
        cert: fs::read(dir.join("console.crt")).unwrap(),
        key: fs::read(dir.join("console.key")).unwrap(),
        peers: fs::read(dir.join("paired.bin")).unwrap().as_chunks().0.to_vec(),
    };
    Console::start_paired(sd.path(), 1, pairing).unwrap()
}

fn can_connect(console: &Console, settings: &Settings, expected: Fingerprint) -> bool {
    let identity = settings.identity().unwrap();
    let tls = TlsConnector::new(console.addr, expected, &identity, Duration::from_secs(5)).unwrap();
    Client::new(tls).reconnect().is_ok()
}

#[test]
fn paired_computers_can_connect() {
    let _turn = ONE_CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
    let (sd, (dir_a, a), (_dir_b, b), (_dir_c, stranger)) = (sd_card(), computer(), computer(), computer());
    let console = pair(&a, sd.path()).unwrap();
    assert_eq!(pair(&b, sd.path()).unwrap(), console);
    // Doing it again changes nothing.
    assert_eq!(pair(&a, sd.path()).unwrap(), console);
    assert_eq!(fs::read(sd.path().join("nxbridge/paired.bin")).unwrap().len(), 64);
    // Later runs of the program find the same settings.
    let a = Settings::open_in(dir_a.path().into()).unwrap();
    assert_eq!(a.consoles().unwrap(), [console]);

    let running = start(&sd);
    assert!(can_connect(&running, &a, console));
    assert!(can_connect(&running, &b, console));
    assert!(!can_connect(&running, &stranger, console));
}

#[test]
fn pairing_again_completes_an_interrupted_one() {
    let _turn = ONE_CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
    let (sd, (_dir, pc)) = (sd_card(), computer());
    pair(&pc, sd.path()).unwrap();
    let at = |name: &str| sd.path().join("nxbridge").join(name);
    let cert = fs::read(at("console.crt")).unwrap();
    let other_key = {
        let other = sd_card();
        pair(&pc, other.path()).unwrap();
        fs::read(other.path().join("nxbridge/console.key")).unwrap()
    };

    let damage: [&dyn Fn(); 5] = [
        // New key, old certificate.
        &|| fs::write(at("console.key"), &other_key).unwrap(),
        &|| fs::write(at("console.key"), b"").unwrap(),
        &|| fs::write(at("console.crt"), &cert[..cert.len() / 2]).unwrap(),
        &|| fs::remove_file(at("console.crt")).unwrap(),
        &|| fs::remove_file(at("console.key")).unwrap(),
    ];
    for (i, damage) in damage.iter().enumerate() {
        // The list of computers is written last, so an interrupted first
        // pairing leaves none.
        fs::remove_file(at("paired.bin")).unwrap();
        damage();
        let console = pair(&pc, sd.path()).unwrap();
        assert!(can_connect(&start(&sd), &pc, console), "interruption {i}");
        assert!(pc.consoles().unwrap().contains(&console));
    }

    // Once another computer is paired, the same is damage, and nothing changes.
    let (_dir_b, other) = computer();
    let console = pair(&other, sd.path()).unwrap();
    let files = ["console.key", "console.crt", "paired.bin"];
    let intact = files.map(|f| fs::read(at(f)).unwrap());
    for (i, damage) in damage.iter().enumerate() {
        damage();
        let before = files.map(|f| fs::read(at(f)).ok());
        for settings in [&pc, &other, &computer().1] {
            let known = settings.consoles().unwrap();
            assert!(matches!(pair(settings, sd.path()), Err(PairError::DamagedIdentity)), "damage {i}");
            assert_eq!(settings.consoles().unwrap(), known);
        }
        assert_eq!(files.map(|f| fs::read(at(f)).ok()), before, "damage {i}");
        for (name, content) in files.iter().zip(&intact) {
            fs::write(at(name), content).unwrap();
        }
        // With a backup, everything is as before.
        let running = start(&sd);
        assert!(can_connect(&running, &pc, console) && can_connect(&running, &other, console));
    }

    // Starting over takes a decision.
    damage[0]();
    reset(&pc, sd.path()).unwrap();
    reset(&pc, sd.path()).unwrap();
    assert!(!pc.consoles().unwrap().contains(&console));
    let new = pair(&pc, sd.path()).unwrap();
    assert_ne!(new, console);
    let running = start(&sd);
    assert!(can_connect(&running, &pc, new) && !can_connect(&running, &other, console));
    assert!(matches!(reset(&pc, TempDir::new().unwrap().path()), Err(PairError::NotAnSdCard)));
}

#[test]
fn an_incomplete_identity_is_replaced_only_before_the_first_pairing() {
    let ((dir_a, a), (dir_b, b)) = (computer(), computer());
    let old = a.identity().unwrap();
    assert_eq!(a.identity().unwrap().cert(), old.cert());
    b.identity().unwrap();
    let at = |name: &str| dir_a.path().join(name);
    let mix_up = || {
        fs::copy(dir_b.path().join("identity.key"), at("identity.key")).unwrap();
    };
    mix_up();
    let new = a.identity().unwrap();
    assert!(new.is_complete() && new.cert() != old.cert());
    assert_eq!(a.identity().unwrap().cert(), new.cert());

    let sd = sd_card();
    pair(&a, sd.path()).unwrap();
    let list = fs::read(sd.path().join("nxbridge/paired.bin")).unwrap();
    let key = fs::read(at("identity.key")).unwrap();
    let missing = || fs::remove_file(at("identity.crt")).unwrap();
    let damage: [&dyn Fn(); 2] = [&mix_up, &missing];
    for damage in damage {
        damage();
        assert!(a.identity().is_err() && pair(&a, sd.path()).is_err() && unpair(&a, sd.path()).is_err());
        assert_eq!(fs::read(sd.path().join("nxbridge/paired.bin")).unwrap(), list);
        assert_eq!(a.consoles().unwrap().len(), 1);
        fs::write(at("identity.key"), &key).unwrap();
        fs::write(at("identity.crt"), new.cert()).unwrap();
        assert_eq!(a.identity().unwrap().cert(), new.cert());
    }
}

#[test]
fn pairings_can_be_ended() {
    let _turn = ONE_CONSOLE.lock().unwrap_or_else(PoisonError::into_inner);
    let (sd, (_dir_a, a), (_dir_b, b), (_dir_c, c)) = (sd_card(), computer(), computer(), computer());
    let list = sd.path().join("nxbridge/paired.bin");
    assert!(!unpair(&a, sd.path()).unwrap());
    assert!(!list.exists());
    for settings in [&a, &b, &c] {
        pair(settings, sd.path()).unwrap();
    }
    let console = a.consoles().unwrap()[0];

    assert!(unpair(&b, sd.path()).unwrap());
    assert!(!unpair(&b, sd.path()).unwrap());
    assert!(b.consoles().unwrap().is_empty());
    assert_eq!(remove_others(&a, sd.path()).unwrap(), 1);
    assert_eq!(remove_others(&a, sd.path()).unwrap(), 0);
    let running = start(&sd);
    assert!(can_connect(&running, &a, console));
    assert!(!can_connect(&running, &b, console));
    assert!(!can_connect(&running, &c, console));

    assert!(unpair(&a, sd.path()).unwrap());
    assert_eq!(fs::read(&list).unwrap(), []);
    fs::write(&list, [1; 33]).unwrap();
    assert!(matches!(unpair(&a, sd.path()), Err(PairError::Damaged)));
    assert_eq!(fs::read(&list).unwrap(), [1; 33]);
}

#[test]
fn the_private_key_is_not_stored_in_the_clear() {
    let (dir, settings) = computer();
    let key = settings.identity().unwrap().key().to_vec();
    let stored = fs::read(dir.path().join("identity.key")).unwrap();
    // Compares a part from the middle, which holds the secret itself.
    assert!(!stored.windows(16).any(|w| w == &key[36..52]));
    assert_eq!(settings.identity().unwrap().key(), key);

    // A damaged key must not be replaced by a new one.
    fs::write(dir.path().join("identity.key"), b"damaged").unwrap();
    assert!(settings.identity().is_err());
    assert_eq!(fs::read(dir.path().join("identity.key")).unwrap(), b"damaged");
}

#[test]
fn other_folders_and_damaged_lists_are_left_alone() {
    let (_dir, settings) = computer();
    let folder = TempDir::new().unwrap();
    assert!(matches!(pair(&settings, folder.path()), Err(PairError::NotAnSdCard)));
    assert!(fs::read_dir(folder.path()).unwrap().next().is_none());

    let sd = sd_card();
    fs::create_dir(sd.path().join("nxbridge")).unwrap();
    let list = sd.path().join("nxbridge/paired.bin");
    fs::write(&list, [1; 33]).unwrap();
    assert!(matches!(pair(&settings, sd.path()), Err(PairError::Damaged)));
    fs::write(&list, [1; 256]).unwrap();
    assert!(matches!(pair(&settings, sd.path()), Err(PairError::TooManyComputers)));
    assert_eq!(fs::read(&list).unwrap(), [1; 256]);
    assert!(settings.consoles().unwrap().is_empty());
}

#[test]
fn the_folder_for_backups_can_be_chosen() {
    let dir = TempDir::new().unwrap();
    let settings = Settings::open_in(dir.path().into()).unwrap();
    let (first, is_chosen) = settings.backup_folder().unwrap();
    assert!(first.is_absolute() && !is_chosen);
    settings.set_backup_folder(r"X:\セーブ").unwrap();
    assert_eq!(settings.backup_folder().unwrap(), (r"X:\セーブ".into(), true));
    // One that depends on where a program was started could be anywhere.
    settings.set_backup_folder("backups").unwrap();
    assert_eq!(settings.backup_folder().unwrap(), (first, false));
}
