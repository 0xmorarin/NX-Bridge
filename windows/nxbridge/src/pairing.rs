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
    Local(io::Error),
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnSdCard => f.write_str("this is not the SD card of a Nintendo Switch with Atmosphère"),
            Self::TooManyComputers => {
                write!(f, "the console is already paired with {MAX_COMPUTERS} computers")
            }
            Self::Damaged => f.write_str("the list of paired computers on the SD card is damaged"),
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

/// Pairs this computer with the console that `sd` is the SD card of.
///
/// The card has to be in this computer: whoever holds it can already read and
/// change everything on it, so nothing else needs to be proved. Computers that
/// are paired already stay so. The console notices when it is next started.
pub fn pair(settings: &Settings, sd: &Path) -> Result<Fingerprint, PairError> {
    if !sd.join("atmosphere").is_dir() {
        return Err(PairError::NotAnSdCard);
    }
    let dir = sd.join("nxbridge");
    let paired_path = dir.join("paired.bin");
    let mut paired = files::read(&paired_path)?.unwrap_or_default();
    if !paired.len().is_multiple_of(FINGERPRINT_LEN) {
        return Err(PairError::Damaged);
    }
    let own = Fingerprint::of(settings.identity()?.cert());
    let known = paired.chunks(FINGERPRINT_LEN).any(|f| f == own.0);
    if !known && paired.len() >= MAX_COMPUTERS * FINGERPRINT_LEN {
        return Err(PairError::TooManyComputers);
    }

    fs::create_dir_all(&dir)?;
    let (cert_path, key_path) = (dir.join("console.crt"), dir.join("console.key"));
    let console = match (files::read(&cert_path)?, files::read(&key_path)?) {
        (Some(cert), Some(_)) => Fingerprint::of(&cert),
        _ => {
            let identity = Identity::generate()?;
            files::write(&key_path, identity.key())?;
            files::write(&cert_path, identity.cert())?;
            Fingerprint::of(identity.cert())
        }
    };
    settings.add_console(console)?;
    if !known {
        paired.extend_from_slice(&own.0);
        files::write(&paired_path, &paired)?;
    }
    Ok(console)
}
