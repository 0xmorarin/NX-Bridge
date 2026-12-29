use std::collections::HashMap;

use nxbridge_core::{Meta, Page, Remote, RemoteError, SaveId, Saves, System, Volume};

use crate::create::SaveSource;

/// A save on a connected console.
pub struct ConsoleSave<'a, S: Saves> {
    pub(crate) console: &'a mut S,
    pub(crate) save: SaveId,
    system: System,
    /// That of the save when it was last opened on purpose.
    pub(crate) revision: u64,
    /// The files that were listed since then.
    pub(crate) files: HashMap<String, Meta>,
}

impl<'a, S: Saves> ConsoleSave<'a, S> {
    /// Nothing is asked of the console yet. All fails if it does not run `system`
    /// any more.
    pub fn new(console: &'a mut S, save: SaveId, system: System) -> Self {
        Self { console, save, system, revision: 0, files: HashMap::new() }
    }

    /// Other systems can have the same save. As this is asked after opening it,
    /// and the save is closed with the connection, what is read afterwards
    /// belongs to the right one.
    fn open(&mut self) -> Result<u64, RemoteError> {
        let revision = self.console.open_save(&self.save)?;
        if self.console.system()? != self.system {
            return Err(RemoteError::Failed("the console was restarted".into()));
        }
        Ok(revision)
    }
}

impl<S: Saves> Drop for ConsoleSave<'_, S> {
    fn drop(&mut self) {
        // The console does so by itself after a while.
        let _ = self.console.close_save();
    }
}

impl<S: Saves> Remote for ConsoleSave<'_, S> {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.files.get(path).copied().ok_or(RemoteError::NotFound)
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.console.read_save(path, version, offset, buf)
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        Err(RemoteError::Failed("a save has no free space to tell".into()))
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        let mut entries = self.console.save_folder(path, self.revision)?;
        let parent = path.trim_end_matches('/');
        for entry in entries.iter().filter(|e| !e.is_dir) {
            self.files.insert(format!("{parent}/{}", entry.name), entry.meta);
        }
        let total = entries.len() as u32;
        entries.drain(..entries.len().min(first as usize));
        Ok(Page { total, entries })
    }

    /// If the save changed, reading fails afterwards, as the revision does not
    /// match any more.
    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.console.reconnect()?;
        self.open().map(drop)
    }
}

impl<S: Saves> SaveSource for ConsoleSave<'_, S> {
    fn revision(&mut self) -> Result<Option<u64>, RemoteError> {
        let revision = self.open()?;
        if revision != self.revision {
            self.files.clear();
        }
        self.revision = revision;
        Ok(Some(revision))
    }
}
