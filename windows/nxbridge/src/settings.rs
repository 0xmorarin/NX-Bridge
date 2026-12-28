use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

use nxbridge_core::tls::{Fingerprint, Identity};

use crate::protect::{protect, unprotect};
use crate::{Activity, Overview, activity, files, status_file};

/// Most that the name of a drive can hold, in UTF-16 units.
const NAME_LEN: usize = 32;

/// Makes a name fit to be that of a drive.
fn clean_name(name: &str) -> String {
    let mut len = 0;
    let visible: String = name.chars().filter(|c| !c.is_control()).collect();
    let fits = |c: &char| {
        len += c.len_utf16();
        len <= NAME_LEN
    };
    visible.trim().chars().take_while(fits).collect::<String>().trim_end().into()
}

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

    /// What was noted about a console, if it makes sense.
    fn note<T: FromStr>(&self, folder: &str, console: Fingerprint) -> io::Result<Option<T>> {
        let data = files::read(&self.dir.join(folder).join(format!("{console:?}")))?;
        Ok(data.and_then(|d| std::str::from_utf8(&d).ok()?.trim().parse().ok()))
    }

    fn set_note(&self, folder: &str, console: Fingerprint, note: &str) -> io::Result<()> {
        fs::create_dir_all(self.dir.join(folder))?;
        files::write(&self.dir.join(folder).join(format!("{console:?}")), note.as_bytes())
    }

    /// Where the console was last found.
    pub fn address(&self, console: Fingerprint) -> io::Result<Option<SocketAddr>> {
        self.note("addresses", console)
    }

    pub fn set_address(&self, console: Fingerprint, addr: SocketAddr) -> io::Result<()> {
        self.set_note("addresses", console, &addr.to_string())
    }

    /// The letter that the console's drive had last.
    pub fn letter(&self, console: Fingerprint) -> io::Result<Option<char>> {
        self.note("letters", console)
    }

    pub fn set_letter(&self, console: Fingerprint, letter: char) -> io::Result<()> {
        self.set_note("letters", console, &letter.to_string())
    }

    /// What the user calls the console, if anything.
    pub fn name(&self, console: Fingerprint) -> io::Result<Option<String>> {
        let name: Option<String> = self.note("names", console)?;
        Ok(name.map(|n| clean_name(&n)).filter(|n| !n.is_empty()))
    }

    /// Without any visible characters, the console has no name again.
    pub fn set_name(&self, console: Fingerprint, name: &str) -> io::Result<()> {
        self.set_note("names", console, &clean_name(name))
    }

    /// Whether changed saves of the console are backed up without being asked for.
    pub fn is_automatic(&self, console: Fingerprint) -> bool {
        matches!(self.note::<String>("automatic", console), Ok(Some(note)) if note == "on")
    }

    pub fn set_automatic(&self, console: Fingerprint, is_automatic: bool) -> io::Result<()> {
        self.set_note("automatic", console, if is_automatic { "on" } else { "off" })
    }

    /// The code of the language the user chose, or `None` for that of Windows.
    pub fn language(&self) -> io::Result<Option<String>> {
        let data = files::read(&self.dir.join("language"))?;
        Ok(data.and_then(|d| String::from_utf8(d).ok()).filter(|code| !code.is_empty()))
    }

    pub fn set_language(&self, code: Option<&str>) -> io::Result<()> {
        files::write(&self.dir.join("language"), code.unwrap_or_default().as_bytes())
    }

    /// Where backups are kept, and whether the user chose it.
    ///
    /// Without a choice they are next to the user's documents rather than among
    /// them, as those are often copied to other computers.
    pub fn backup_folder(&self) -> io::Result<(PathBuf, bool)> {
        let data = files::read(&self.dir.join("backup-folder"))?;
        let chosen = data.and_then(|d| String::from_utf8(d).ok()).map(PathBuf::from);
        if let Some(folder) = chosen.filter(|f| f.is_absolute()) {
            return Ok((folder, true));
        }
        let home = std::env::var_os("USERPROFILE")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "USERPROFILE is not set"))?;
        Ok((PathBuf::from(home).join("NX Bridge Backups"), false))
    }

    pub fn set_backup_folder(&self, folder: &str) -> io::Result<()> {
        files::write(&self.dir.join("backup-folder"), folder.as_bytes())
    }

    /// Tells other programs what [`crate::keep_connected`] is doing.
    pub fn set_overview(&self, overview: &Overview) -> io::Result<()> {
        files::write(&self.dir.join("status"), status_file::write(overview).as_bytes())
    }

    /// What was told last. It is old if no [`crate::Instance`] is running.
    pub fn overview(&self) -> io::Result<Overview> {
        let data = files::read(&self.dir.join("status"))?.unwrap_or_default();
        Ok(status_file::read(&String::from_utf8_lossy(&data)))
    }

    /// Remembers what has happened, so that the user can look it up.
    pub fn add_activity(&self, new: &[Activity]) -> io::Result<()> {
        activity::add(&self.dir.join("activity"), new)
    }

    /// What has happened lately, the oldest first.
    pub fn activity(&self) -> io::Result<Vec<Activity>> {
        activity::read(&self.dir.join("activity"))
    }

    /// Remembers a paired console.
    pub fn add_console(&self, console: Fingerprint) -> io::Result<()> {
        files::write(&self.dir.join("consoles").join(format!("{console:?}")), &console.0)
    }

    /// Forgets a console. It is not an error if it is not known.
    pub fn remove_console(&self, console: Fingerprint) -> io::Result<()> {
        for folder in ["consoles", "addresses", "letters", "names", "automatic"] {
            match fs::remove_file(self.dir.join(folder).join(format!("{console:?}"))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// It deletes only what it knows, so that nothing of the user is lost.
    #[test]
    fn the_installer_knows_all_settings() {
        let dir = tempfile::TempDir::new().unwrap();
        let settings = Settings::open_in(dir.path().into()).unwrap();
        let console = Fingerprint([0xa5; 32]);
        settings.identity().unwrap();
        settings.add_console(console).unwrap();
        settings.set_address(console, "127.0.0.1:1".parse().unwrap()).unwrap();
        settings.set_letter(console, 'N').unwrap();
        settings.set_name(console, "x").unwrap();
        assert!(!settings.is_automatic(console), "only if the user wants it");
        settings.set_automatic(console, true).unwrap();
        settings.set_language(Some("en")).unwrap();
        settings.set_backup_folder("C:\\x").unwrap();
        settings.set_overview(&Overview::default()).unwrap();
        settings.add_activity(&[Activity::now(console, crate::Event::Connected)]).unwrap();

        let installer = include_str!("../../installer/nx-bridge.iss");
        let known = |name: &str| -> Vec<&str> {
            let (_, list) = installer.split_once(&format!("{name} = '")).unwrap();
            list.split_once('\'').unwrap().0.split('|').collect()
        };
        let (mut files, mut folders) = (Vec::new(), Vec::new());
        for entry in fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if entry.path().is_dir() {
                let notes: Vec<_> =
                    fs::read_dir(entry.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
                assert_eq!(notes, [format!("{console:?}").as_str()]);
                folders.push(name);
            } else {
                files.push(name);
            }
        }
        files.sort();
        folders.sort();
        assert_eq!(files, known("SettingsFiles"));
        assert_eq!(folders, known("SettingsFolders"));
    }
}
