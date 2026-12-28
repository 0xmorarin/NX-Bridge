use std::fmt;

pub type Digest = [u8; 32];

/// Identifies one version of a file on the console.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub len: u64,
    /// Changes whenever the file's content may have changed.
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// The connection was lost; the request may succeed after reconnecting.
    Disconnected,
    NotFound,
    /// The console refused the request or failed to carry it out.
    Failed(String),
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disconnected => f.write_str("the console disconnected"),
            Self::NotFound => f.write_str("the file does not exist on the console"),
            Self::Failed(why) => write!(f, "the console reported an error: {why}"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// Files on a connected console.
pub trait Remote {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError>;
    /// Reads at `offset`, returning the number of bytes placed in `buf`.
    fn read_at(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, RemoteError>;
    /// SHA-256 of the file, computed on the console.
    fn sha256(&mut self, path: &str) -> Result<Digest, RemoteError>;
    fn reconnect(&mut self) -> Result<(), RemoteError>;
}
