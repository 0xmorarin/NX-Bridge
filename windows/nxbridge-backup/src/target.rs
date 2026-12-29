use nxbridge_core::tls::Fingerprint;
use nxbridge_core::{
    ChangeSaves, Digest, MAX_CHANGE, Meta, Page, Remote, RemoteError, SaveChange, SaveId, System, Volume,
};
use sha2::{Digest as _, Sha256};

use crate::console::ConsoleSave;
use crate::create::SaveSource;
use crate::manifest::Save;
use crate::restore::{Opened, Room, SaveTarget};

/// A save on a connected console that can be changed.
pub struct ConsoleTarget<'a, S: ChangeSaves> {
    source: ConsoleSave<'a, S>,
    console: Fingerprint,
    is_changing: bool,
}

impl<'a, S: ChangeSaves> ConsoleTarget<'a, S> {
    /// `id` is what the connection has proven the console to be. As with
    /// [`ConsoleSave`], all fails if it does not run `system` any more.
    pub fn new(console: &'a mut S, id: Fingerprint, save: SaveId, system: System) -> Self {
        Self { source: ConsoleSave::new(console, save, system), console: id, is_changing: false }
    }

    fn change(&mut self, change: SaveChange) -> Result<(), RemoteError> {
        self.source.console.change_save(change)
    }
}

impl<S: ChangeSaves> Remote for ConsoleTarget<'_, S> {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.source.stat(path)
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.source.read_at(path, version, offset, buf)
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        self.source.volume()
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        self.source.list_page(path, first)
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.is_changing = false;
        self.source.reconnect()
    }
}

impl<S: ChangeSaves> SaveSource for ConsoleTarget<'_, S> {
    fn revision(&mut self) -> Result<Option<u64>, RemoteError> {
        // Opens it again, which ends a session for changes.
        self.is_changing = false;
        self.source.revision()
    }
}

impl<S: ChangeSaves> SaveTarget for ConsoleTarget<'_, S> {
    fn opened(&mut self) -> Result<Opened, RemoteError> {
        // Opening tells the revision that the save has now. The session for changes
        // must not end here. For it, the console compares the revision itself, with
        // each read and before it keeps the changes.
        if !self.is_changing {
            self.revision()?;
        }
        let System { environment, run } = self.source.console.system()?;
        let SaveId { title, user, kind, index } = self.source.save;
        let save = Save { console: self.console, environment, title, kind, user, index };
        Ok(Opened { save, run, revision: self.source.revision })
    }

    fn reopen(&mut self) -> Result<(), RemoteError> {
        match self.revision() {
            Err(RemoteError::Disconnected) => {
                self.source.console.reconnect()?;
                self.revision().map(drop)
            }
            result => result.map(drop),
        }
    }

    fn begin(&mut self, expected: &Opened) -> Result<Room, RemoteError> {
        let room = self.source.console.begin_changes(&self.source.save, expected.revision)?;
        self.is_changing = true;
        self.source.revision = expected.revision;
        self.source.files.clear();
        // The console could have been restarted before. From here on that would end
        // the connection, and the changes with it.
        if self.opened()? != *expected {
            return Err(RemoteError::Changed);
        }
        // Without that the console refuses to begin.
        Ok(Room { total: room.total, step: room.step, block: room.block, is_exclusive: true })
    }

    fn remove(&mut self, path: &str) -> Result<(), RemoteError> {
        self.change(SaveChange::Remove(path))
    }

    fn make_folder(&mut self, path: &str) -> Result<(), RemoteError> {
        self.change(SaveChange::MakeFolder(path))
    }

    fn make_file(&mut self, path: &str, len: u64) -> Result<(), RemoteError> {
        self.change(SaveChange::MakeFile(path, len))
    }

    fn write_at(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<(), RemoteError> {
        for (i, part) in data.chunks(MAX_CHANGE).enumerate() {
            self.change(SaveChange::Write(path, offset + (i * MAX_CHANGE) as u64, part))?;
        }
        Ok(())
    }

    fn digest(&mut self, path: &str) -> Result<Digest, RemoteError> {
        let Meta { len, version, .. } = self.stat(path)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0; 256 * 1024];
        let mut done = 0;
        while done < len {
            let most = (len - done).min(buf.len() as u64) as usize;
            let n = self.source.console.read_save(path, version, done, &mut buf[..most])?;
            if n == 0 {
                return Err(RemoteError::Changed);
            }
            hash.update(&buf[..n]);
            done += n as u64;
        }
        Ok(hash.finalize().into())
    }

    fn commit(&mut self, _: &Opened) -> Result<(), RemoteError> {
        // The console compares the revision, and closes the save whatever happens.
        self.is_changing = false;
        self.change(SaveChange::Commit)
    }

    fn abort(&mut self) {
        self.is_changing = false;
        // Without a connection, the console does so by itself.
        let _ = self.source.console.close_save();
    }
}
