use crate::{Entry, Remote, RemoteError};

/// Most saves that a console can list, which bounds the memory used.
pub const MAX_SAVES: usize = 65_536;

/// Which of a console's systems a save belongs to. They have separate saves,
/// even of the same title and user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Environment {
    /// The one in the console's own memory.
    SysMmc,
    /// One on the SD card, with the id it has there if that is known.
    EmuMmc(Option<u32>),
}

/// Kinds of saves that can be read. There are none for those of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SaveKind {
    Account = 1,
    Bcat = 2,
    Device = 3,
    Cache = 4,
    /// A cache on the SD card. A title can have one here and one there.
    CacheOnSd = 5,
}

impl SaveKind {
    pub const ALL: [Self; 5] = [Self::Account, Self::Bcat, Self::Device, Self::Cache, Self::CacheOnSd];

    pub(crate) fn from_byte(b: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| *k as u8 == b)
    }
}

/// Tells a save apart from all others of one environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SaveId {
    pub title: u64,
    /// The user's id on the console, or 0 if the save belongs to all of them.
    pub user: u128,
    pub kind: SaveKind,
    /// Tells several caches of a title apart, otherwise 0.
    pub index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveInfo {
    pub id: SaveId,
    /// Room that the save takes on the console, not the length of its files.
    pub size: u64,
}

/// Consoles that offer their saves, for reading only.
///
/// One save is open at a time. The console closes it when its title is started,
/// after a while without requests, after sleep, and with the connection. Then
/// reading fails with [`RemoteError::Changed`], and it has to be opened again.
pub trait Saves: Remote {
    fn environment(&mut self) -> Result<Environment, RemoteError>;
    fn saves(&mut self) -> Result<Vec<SaveInfo>, RemoteError>;
    /// Opens a save and returns the number of its last change. Fails with
    /// [`RemoteError::Busy`] while its title is running or suspended. Other
    /// titles do not matter.
    fn open_save(&mut self, save: &SaveId) -> Result<u64, RemoteError>;
    /// Lists a folder of the open save. `revision` becomes the version of its
    /// entries.
    fn save_folder(&mut self, path: &str, revision: u64) -> Result<Vec<Entry>, RemoteError>;
    /// Like [`Remote::read_range`], for a file of the open save, which must still
    /// have the given revision.
    fn read_save(
        &mut self,
        path: &str,
        revision: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError>;
    fn close_save(&mut self) -> Result<(), RemoteError>;
}
