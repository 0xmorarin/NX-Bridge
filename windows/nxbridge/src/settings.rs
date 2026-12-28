use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use nxbridge_core::tls::{Fingerprint, Identity};

use crate::files;
use crate::protect::{protect, unprotect};

/// The folder with this computer's identity and the consoles it knows.
pub struct Settings {
    dir: PathBuf,
}

impl Settings {
    /// Uses the current user's folder for local settings.
    pub fn open() -> io::Result<Self> {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
        Self::open_in(PathBuf::from(base).join("NX Bridge"))
    }

    pub fn open_in(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(dir.join("consoles"))?;
        Ok(Self { dir })
    }

    /// This computer's identity, created on first use.
    ///
    /// A damaged one is an error, as replacing it would silently end all
    /// pairings. Only without any of those is it taken for the rest of an
    /// interrupted first use, and replaced.
    pub fn identity(&self) -> io::Result<Identity> {
        let (cert_path, key_path) = (self.dir.join("identity.crt"), self.dir.join("identity.key"));
        if let (Some(cert), Some(key)) = (files::read(&cert_path)?, files::read(&key_path)?) {
            let identity = Identity::from_der(cert, unprotect(&key)?);
            if identity.is_complete() {
                return Ok(identity);
            }
        }
        if !self.consoles()?.is_empty() {
            let why = format!(
                "this computer's key or certificate is damaged; restore the folder {} from a backup, \
                 or delete it and pair this computer with its consoles again",
                self.dir.display()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, why));
        }
        let identity = Identity::generate()?;
        files::write(&key_path, &protect(identity.key())?)?;
        files::write(&cert_path, identity.cert())?;
        Ok(identity)
    }

    /// Where a console was last found.
    pub fn address(&self) -> io::Result<Option<SocketAddr>> {
        let data = files::read(&self.dir.join("address"))?;
        Ok(data.and_then(|d| std::str::from_utf8(&d).ok()?.trim().parse().ok()))
    }

    pub fn set_address(&self, addr: SocketAddr) -> io::Result<()> {
        files::write(&self.dir.join("address"), addr.to_string().as_bytes())
    }

    /// Remembers a paired console.
    pub fn add_console(&self, console: Fingerprint) -> io::Result<()> {
        files::write(&self.dir.join("consoles").join(format!("{console:?}")), &console.0)
    }

    /// Forgets a console. It is not an error if it is not known.
    pub fn remove_console(&self, console: Fingerprint) -> io::Result<()> {
        match fs::remove_file(self.dir.join("consoles").join(format!("{console:?}"))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// All paired consoles.
    pub fn consoles(&self) -> io::Result<Vec<Fingerprint>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(self.dir.join("consoles"))? {
            // Skips what an interrupted write may have left.
            if let Ok(bytes) = fs::read(entry?.path())?.try_into() {
                found.push(Fingerprint(bytes));
            }
        }
        Ok(found)
    }
}
