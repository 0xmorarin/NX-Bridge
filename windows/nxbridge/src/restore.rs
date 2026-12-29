//! Puts backups back for other programs, see [`BackupService`].

use std::io::Write;
use std::path::{Path, PathBuf};

use nxbridge_backup::{ConsoleTarget, Folders, Options, RestoreError, Save};
use nxbridge_core::tls::{Fingerprint, TlsConnector};
use nxbridge_core::{RemoteError, SaveId, Saves};

use crate::backups::{ask, progress_of, teller};
use crate::{BackupClient, BackupService, Event, SaveProblem, Shared};

impl From<RestoreError> for SaveProblem {
    fn from(e: RestoreError) -> Self {
        match e {
            RestoreError::Damaged(_) => Self::Damaged,
            RestoreError::OtherSave | RestoreError::UnknownSystem => Self::OtherSystem,
            RestoreError::Unsupported => Self::Unsupported,
            RestoreError::Before(e) => e.into(),
            RestoreError::TooLarge { .. } | RestoreError::Remote(RemoteError::NoSpace) => Self::TooLarge,
            RestoreError::Remote(e) => e.into(),
            RestoreError::Unknown { .. } => Self::Unknown,
            RestoreError::Cancelled => Self::Cancelled,
            e => Self::Other(e.to_string()),
        }
    }
}

impl BackupService {
    pub(crate) fn restore<'a>(
        &self,
        console: Fingerprint,
        client: &mut Shared<TlsConnector>,
        words: &mut impl Iterator<Item = &'a str>,
        out: &mut impl Write,
    ) -> Result<(), SaveProblem> {
        let nonsense = || SaveProblem::Other("the request makes no sense".into());
        let is_backed_up = match words.next() {
            Some("1") => true,
            Some("0") => false,
            _ => return Err(nonsense()),
        };
        let folder = PathBuf::from(words.collect::<Vec<_>>().join(" "));
        let folders = Folders::new(self.settings.backup_folder()?.0);
        // Nothing else is ever put into a save.
        let backup = folders.list()?.into_iter().find(|b| b.folder == folder);
        let save = backup.and_then(|b| b.content.ok()).ok_or(SaveProblem::Damaged)?.save;
        if save.console != console {
            return Err(nonsense());
        }
        let Save { title, user, kind, index, .. } = save;
        let id = SaveId { title, user, kind, index };
        let result = ask(client, Shared::system).map_err(SaveProblem::from).and_then(|system| {
            if !system.environment.is_same(save.environment) {
                return Err(SaveProblem::OtherSystem);
            }
            let mut target = ConsoleTarget::new(client, console, id, system);
            let options = Options::default();
            Ok(folders.restore(save, &mut target, &folder, is_backed_up, options, teller(out))?)
        });
        match &result {
            Ok(_) => self.remember(console, Event::Restored { save: id }),
            Err(SaveProblem::Cancelled) => {}
            Err(why) => self.remember(console, Event::NotRestored { save: id, why: why.clone() }),
        }
        writeln!(out, "restored {}", if result?.is_changed { "changed" } else { "same" })?;
        Ok(())
    }
}

impl BackupClient {
    /// Makes a save on the console the same as the backup in `folder`, after a
    /// backup of what is in it if `is_backed_up`. Returns whether it was different.
    ///
    /// Unless the problem is [`SaveProblem::Unknown`], the save is as before after
    /// one. `progress` gets the bytes sent and their total from time to time.
    pub fn restore_save(
        &self,
        console: Fingerprint,
        folder: &Path,
        is_backed_up: bool,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<bool, SaveProblem> {
        let request = format!("restore-save {console:?} {} {}", u8::from(is_backed_up), folder.display());
        let mut answer = self.ask(&request)?;
        loop {
            let line = Self::next(&mut answer).map_err(|e| match e {
                // The other program ended, at a moment that nobody knows.
                SaveProblem::NotRunning => SaveProblem::Unknown,
                e => e,
            })?;
            match line.strip_prefix("restored ") {
                Some(what) => return Ok(what != "same"),
                None => {
                    let (done, total) = progress_of(&line).map_err(|_| SaveProblem::Unknown)?;
                    progress(done, total);
                }
            }
        }
    }
}
