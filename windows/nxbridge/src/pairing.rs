use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

use nxbridge_core::tls::{Fingerprint, Identity};

use crate::{Settings, files};

/// Limit of the console.
const MAX_COMPUTERS: usize = 8;
const FINGERPRINT_LEN: usize = 32;

#[derive(Debug)]
pub enum PairError {
    /// The folder does not look like the SD card of a console with Atmosphère.
    NotAnSdCard,
    /// The console is paired with as many computers as it can be.
    TooManyComputers,
    /// The list of paired computers on the SD card is damaged.
    Damaged,
    /// The console's key or certificate is damaged, and computers are paired
    /// with it.
    DamagedIdentity,
    Local(io::Error),
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnSdCard => f.write_str("this is not the SD card of a Nintendo Switch with Atmosphère"),
            Self::TooManyComputers => {
                write!(f, "the console is already paired with {MAX_COMPUTERS} computers")
            }
            Self::Damaged => f.write_str(
                "the list of paired computers on the SD card is damaged; restore the card's folder \
                 nxbridge from a backup, or use \"nxbridge reset\" and pair all computers again",
            ),
            Self::DamagedIdentity => f.write_str(
                "the console's key or certificate on the SD card is damaged; restore the card's folder \
                 nxbridge from a backup, or use \"nxbridge reset\" and pair all computers again",
            ),
            Self::Local(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PairError {}

impl From<io::Error> for PairError {
    fn from(e: io::Error) -> Self {
        Self::Local(e)
    }
}

/// Fingerprints of the computers the console is paired with, one after another.
fn read_paired(sd: &Path) -> Result<Vec<u8>, PairError> {
    if !sd.join("atmosphere").is_dir() {
        return Err(PairError::NotAnSdCard);
    }
    let paired = files::read(&sd.join("nxbridge/paired.bin"))?.unwrap_or_default();
    if paired.len().is_multiple_of(FINGERPRINT_LEN) { Ok(paired) } else { Err(PairError::Damaged) }
}

/// Keeps only the computers for which `keep` is true. Returns how many went.
fn retain(sd: &Path, keep: impl Fn(&[u8]) -> bool) -> Result<usize, PairError> {
    let paired = read_paired(sd)?;
    let kept: Vec<u8> = paired.chunks(FINGERPRINT_LEN).filter(|f| keep(f)).collect::<Vec<_>>().concat();
    if kept.len() != paired.len() {
        // With an empty list, the console does not open its port at all.
        files::write(&sd.join("nxbridge/paired.bin"), &kept)?;
    }
    Ok((paired.len() - kept.len()) / FINGERPRINT_LEN)
}

/// Ends the pairing of this computer with the console that `sd` is the SD card
/// of. Returns whether there was one. The console notices when it is next
/// started.
pub fn unpair(settings: &Settings, sd: &Path) -> Result<bool, PairError> {
    let own = Fingerprint::of(settings.identity()?.cert());
    let removed = retain(sd, |f| f != own.0)?;
    if let Some(cert) = files::read(&sd.join("nxbridge/console.crt"))? {
        settings.remove_console(Fingerprint::of(&cert))?;
    }
    Ok(removed > 0)
}

/// Ends the pairings of all other computers, for example of one that was lost.
/// Returns how many there were.
pub fn remove_others(settings: &Settings, sd: &Path) -> Result<usize, PairError> {
    let own = Fingerprint::of(settings.identity()?.cert());
    retain(sd, |f| f == own.0)
}

/// Ends all pairings of the console that `sd` is the SD card of, and deletes its
/// key and certificate, damaged or not. The next pairing makes new ones.
pub fn reset(settings: &Settings, sd: &Path) -> Result<(), PairError> {
    if !sd.join("atmosphere").is_dir() {
        return Err(PairError::NotAnSdCard);
    }
    let dir = sd.join("nxbridge");
    if let Some(cert) = files::read(&dir.join("console.crt"))? {
        settings.remove_console(Fingerprint::of(&cert))?;
    }
    // The list goes first: without it, the rest counts as an unfinished pairing.
    for name in ["paired.bin", "console.key", "console.crt"] {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Pairs this computer with the console that `sd` is the SD card of.
///
/// The card has to be in this computer: whoever holds it can already read and
/// change everything on it, so nothing else needs to be proved. Computers that
/// are paired already stay so. The console notices when it is next started.
///
/// If this is interrupted at any point, doing it again completes it. It never
/// ends the pairing of another computer: if that would be needed, it fails and
/// changes nothing.
pub fn pair(settings: &Settings, sd: &Path) -> Result<Fingerprint, PairError> {
    let dir = sd.join("nxbridge");
    let paired_path = dir.join("paired.bin");
    let mut paired = read_paired(sd)?;
    let own = Fingerprint::of(settings.identity()?.cert());
    let known = paired.chunks(FINGERPRINT_LEN).any(|f| f == own.0);
    if !known && paired.len() >= MAX_COMPUTERS * FINGERPRINT_LEN {
        return Err(PairError::TooManyComputers);
    }

    fs::create_dir_all(&dir)?;
    let (cert_path, key_path) = (dir.join("console.crt"), dir.join("console.key"));
    let old_cert = files::read(&cert_path)?;
    let old = old_cert.clone().zip(files::read(&key_path)?).map(|(cert, key)| Identity::from_der(cert, key));
    let console = match old {
        Some(identity) if identity.is_complete() => Fingerprint::of(identity.cert()),
        // The list is written last, so this is not from an interrupted pairing.
        _ if !paired.is_empty() => return Err(PairError::DamagedIdentity),
        _ => {
            if let Some(cert) = old_cert {
                settings.remove_console(Fingerprint::of(&cert))?;
            }
            let identity = Identity::generate()?;
            files::write(&key_path, identity.key())?;
            files::write(&cert_path, identity.cert())?;
            Fingerprint::of(identity.cert())
        }
    };
    #[cfg(feature = "writing")]
    crate::cards::note_system(sd)?;
    settings.add_console(console)?;
    if !known {
        paired.extend_from_slice(&own.0);
        files::write(&paired_path, &paired)?;
    }
    Ok(console)
}
