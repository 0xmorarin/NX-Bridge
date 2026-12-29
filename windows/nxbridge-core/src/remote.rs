use std::fmt;

pub type Digest = [u8; 32];

/// Identifies one version of a file on the console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub len: u64,
    /// Changes whenever the file's content may have changed.
    pub version: u64,
    /// When the file was last modified, in seconds since 1970, or 0 if unknown.
    pub modified: u64,
}

/// Size of the console's storage in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    pub total: u64,
    pub free: u64,
}

/// A file or folder inside a listed folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// One path component, never empty, `.` or `..`.
    pub name: String,
    pub is_dir: bool,
    pub meta: Meta,
}

/// Part of a folder's listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// Number of entries in the whole folder.
    pub total: u32,
    pub entries: Vec<Entry>,
}

/// Something in the console's trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashItem {
    pub id: u64,
    /// Where it was, or `None` if that is not known any more.
    pub path: Option<String>,
    /// Whether it is an earlier version of a file, and not something that was
    /// deleted. These are left if replacing the file was interrupted.
    pub replaced: bool,
    pub is_dir: bool,
    /// Deleting it for good was interrupted. What is left cannot be restored,
    /// only deleted.
    pub is_partial: bool,
    /// The console's storage failed when it was asked about the item. The rest may
    /// be missing or wrong.
    pub is_unclear: bool,
    /// Length of a file, 0 for a folder.
    pub len: u64,
    /// When it was removed, in seconds since 1970, or 0 if unknown.
    pub removed: u64,
}

/// Part of the listing of the trash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashPage {
    /// Where the listing goes on, or `None` at the end.
    pub next: Option<u32>,
    pub items: Vec<TrashItem>,
    /// Differs between two parts if the trash changed since. Something could be
    /// missing between them then.
    pub changes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// The connection was lost; the request may succeed after reconnecting.
    Disconnected,
    /// Data was damaged on the way; reading it again may succeed.
    Corrupt,
    /// The file is no longer the version that was asked for.
    Changed,
    NotFound,
    AlreadyExists,
    NoSpace,
    /// The title of the save is running or suspended, or something uses the save.
    Busy,
    /// The console does not offer its saves.
    NoSaves,
    /// Nobody can tell whether the request was carried out, as the answer was lost.
    Unknown,
    /// Something in the trash is deleted in part.
    Partial,
    /// The folder contains something.
    NotEmpty,
    /// The console refused the request or failed to carry it out.
    Failed(String),
}

/// What a request is about. The console compares it, so that nothing else is
/// changed that has the same path meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    Folder,
    /// A file with this [version](Meta::version).
    File(u64),
}

/// How something is moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// Fails if anything exists at the destination.
    ToFree,
    /// The file with this [version](Meta::version) at the destination goes to the
    /// trash. It comes back if the move fails.
    Replacing(u64),
    /// Only the case of letters changes, so that both paths mean the same.
    Respelling,
}

/// What the console tells about a file that it put in its place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Committed {
    /// The file, unless it was not there any more as it should be.
    pub meta: Option<Meta>,
    /// The id that the replaced file has in the trash.
    pub old: Option<u64>,
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("the console disconnected"),
            Self::Corrupt => f.write_str("the received data does not match the file on the console"),
            Self::Changed => f.write_str("the file changed on the console"),
            Self::NotFound => f.write_str("the file does not exist on the console"),
            Self::AlreadyExists => f.write_str("the file already exists on the console"),
            Self::NoSpace => f.write_str("the console has no space left"),
            Self::Busy => f.write_str("the title of this save is running or suspended"),
            Self::NoSaves => f.write_str("the console does not offer its saves"),
            Self::Unknown => f.write_str("the answer was lost, so it is not known whether this was done"),
            Self::Partial => f.write_str("only a part was deleted"),
            Self::NotEmpty => f.write_str("the folder is not empty"),
            Self::Failed(why) => write!(f, "the console reported an error: {why}"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// Files on a connected console.
pub trait Remote {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError>;
    /// Reads at `offset`, returning the number of bytes placed in `buf`. The
    /// data has been checked against the console's checksum, and comes from
    /// the file's given [version](Meta::version).
    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError>;
    /// Fills `buf` from `offset`, and stops early only at the end of the file or
    /// if the connection is lost on the way. Faster than [`read_at`](Self::read_at)
    /// for a lot of data, as it does not wait for one part to ask for the next.
    fn read_range(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        let mut done = 0;
        while done < buf.len() {
            match self.read_at(path, version, offset + done as u64, &mut buf[done..]) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(RemoteError::Disconnected) if done > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(done)
    }
    fn volume(&mut self) -> Result<Volume, RemoteError>;
    /// Lists a folder, starting at the entry with index `first`.
    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError>;
    fn reconnect(&mut self) -> Result<(), RemoteError>;
}

/// Consoles that accept new files.
///
/// A file is collected out of sight and appears at its path only when
/// committed. A file that is replaced goes to the trash, until the new one has been
/// compared in its place.
/// What is deleted moves to the console's trash, and only [`purge`](Self::purge)
/// destroys it.
///
/// What must not be done twice takes a ticket, and is best called through
/// [`once`](crate::once).
pub trait Store: Remote {
    /// Returns a ticket for one request. If that is sent again, the console only
    /// repeats its answer, and if it does not know the ticket any more, it does
    /// nothing and answers [`RemoteError::Unknown`].
    fn ticket(&mut self) -> Result<u64, RemoteError>;
    /// Prepares to store a file of `len` bytes, and returns an id for it.
    fn begin(&mut self, path: &str, len: u64, modified: u64) -> Result<u64, RemoteError>;
    /// Like [`begin`](Self::begin), for a new version of a file that exists and
    /// has the given [version](Meta::version). It stays until the commit.
    fn begin_replacing(
        &mut self,
        path: &str,
        version: u64,
        len: u64,
        modified: u64,
    ) -> Result<u64, RemoteError>;
    /// Number of bytes stored so far.
    fn stored(&mut self, id: u64) -> Result<u64, RemoteError>;
    /// Adds `data`, which belongs at `offset`, the current end.
    fn append(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), RemoteError>;
    /// SHA-256 of a range, read back from the storage.
    fn check(&mut self, id: u64, offset: u64, len: u32) -> Result<Digest, RemoteError>;
    /// SHA-256 of a range of the file at `path`, which must have the given
    /// [version](Meta::version) and contain all of the range.
    fn digest(&mut self, path: &str, version: u64, offset: u64, len: u32) -> Result<Digest, RemoteError>;
    /// Makes the complete file appear at its path, unless another exists there.
    /// All of it must have been [checked](Self::check), and all of the replaced file
    /// [compared](Self::digest).
    fn commit(&mut self, id: u64) -> Result<Committed, RemoteError>;
    /// Forgets the file and what was stored of it.
    fn abort(&mut self, id: u64) -> Result<(), RemoteError>;
    /// Creates a folder in one that exists.
    fn create_dir(&mut self, ticket: u64, path: &str) -> Result<(), RemoteError>;
    /// Moves a file or folder. Returns the id that a replaced file has in the trash.
    fn rename(
        &mut self,
        ticket: u64,
        from: &str,
        what: Subject,
        to: &str,
        how: Move,
    ) -> Result<Option<u64>, RemoteError>;
    /// Moves a file or an empty folder to the trash, and returns its id there.
    fn trash(&mut self, ticket: u64, path: &str, what: Subject) -> Result<u64, RemoteError>;
    /// Lists the trash, starting at `first`, which is 0 or from the page before.
    fn trash_page(&mut self, first: u32) -> Result<TrashPage, RemoteError>;
    /// Moves something from the trash to `path`. Fails if anything exists there.
    fn restore(&mut self, ticket: u64, id: u64, path: &str) -> Result<(), RemoteError>;
    /// Destroys something in the trash for good.
    fn purge(&mut self, ticket: u64, id: u64) -> Result<(), RemoteError>;
}
