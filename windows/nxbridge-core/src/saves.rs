use crate::{Entry, Remote, RemoteError};

/// Most saves that a console can list, which bounds the memory used.
pub const MAX_SAVES: usize = 65_536;

/// Which of a console's systems a save belongs to. They have separate saves,
/// even of the same title and user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Environment {
    /// The one in the console's own memory.
    SysMmc,
    /// One on the SD card. The id is derived from where the console's settings say
    /// that it is stored, or `None` if they do not tell.
    ///
    /// A boot loader can start another one than the settings say, and copies of an
    /// SD card have the same id. So this is good enough to name a backup, but not
    /// to decide where one may be written to.
    EmuMmc(Option<u64>),
}

impl Environment {
    /// Whether both are the same system as far as the console can tell. Two
    /// unknown ones never are.
    pub fn is_same(self, other: Self) -> bool {
        self == other && self != Self::EmuMmc(None)
    }
}

/// The system that a console runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct System {
    pub environment: Environment,
    /// Different after each start of the console. While it stays, it is certainly
    /// the same system, also if that is unknown.
    pub run: u64,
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
    fn system(&mut self) -> Result<System, RemoteError>;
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

/// How much of a save can be changed at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveRoom {
    /// Content of the whole save.
    pub total: u64,
    /// Changes in one step.
    pub step: u64,
    /// Everything takes a multiple of this.
    pub block: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum SaveChange<'a> {
    /// Removes a file or an empty folder.
    Remove(&'a str),
    MakeFolder(&'a str),
    /// All of its length has to be written next.
    MakeFile(&'a str, u64),
    /// At most [`MAX_CHANGE`] bytes, right after those before.
    Write(&'a str, u64, &'a [u8]),
    /// Keeps all changes and closes the save. After an error, nobody can tell
    /// whether it happened until the save is read again.
    Commit,
}

/// Most data in one [`SaveChange::Write`].
pub const MAX_CHANGE: usize = 32 * 1024;

/// Consoles that let saves be changed. No released one does.
///
/// Reading sees the changes. They are lost with the connection, after any change
/// that fails, and when a save is opened or closed.
pub trait ChangeSaves: Saves {
    /// Opens a save for changes in place of the one that was open, if it still has
    /// this revision.
    fn begin_changes(&mut self, save: &SaveId, revision: u64) -> Result<SaveRoom, RemoteError>;
    fn change_save(&mut self, change: SaveChange) -> Result<(), RemoteError>;
}
