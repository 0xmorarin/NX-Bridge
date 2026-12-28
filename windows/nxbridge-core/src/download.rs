use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::Path;

use sha2::{Digest as _, Sha256};

use crate::{Digest, Meta, Remote, RemoteError};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Size of the only transfer buffer.
    pub chunk_len: usize,
    /// Consecutive failures tolerated without any progress.
    pub max_retries: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { chunk_len: 256 * 1024, max_retries: 5 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub len: u64,
    pub sha256: Digest,
}

#[derive(Debug)]
pub enum DownloadError {
    Remote(RemoteError),
    Local(io::Error),
    /// The destination already exists. It has not been touched.
    DestinationExists,
    /// The file changed on the console during the transfer.
    SourceChanged,
    /// The stored file does not match the received data.
    Corrupt,
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Remote(e) => e.fmt(f),
            Self::Local(e) => write!(f, "could not write the file: {e}"),
            Self::DestinationExists => f.write_str("the destination already exists"),
            Self::SourceChanged => f.write_str("the file changed on the console during the transfer"),
            Self::Corrupt => f.write_str("the stored file does not match the received data"),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<RemoteError> for DownloadError {
    fn from(e: RemoteError) -> Self {
        Self::Remote(e)
    }
}

impl From<io::Error> for DownloadError {
    fn from(e: io::Error) -> Self {
        Self::Local(e)
    }
}

/// Repeats `op` after disconnects and damaged replies, up to `max_retries` times.
pub(crate) fn retrying<R: Remote, T>(
    remote: &mut R,
    max_retries: u32,
    mut op: impl FnMut(&mut R) -> Result<T, RemoteError>,
) -> Result<T, RemoteError> {
    let mut result = op(remote);
    for _ in 0..max_retries {
        match result {
            Err(RemoteError::Disconnected) => result = remote.reconnect().and_then(|()| op(remote)),
            Err(RemoteError::Corrupt) => result = op(remote),
            _ => break,
        }
    }
    result
}

fn hash_file(file: &mut File, buf: &mut [u8]) -> io::Result<Digest> {
    file.rewind()?;
    let mut hasher = Sha256::new();
    loop {
        let n = file.read(buf)?;
        if n == 0 {
            return Ok(hasher.finalize().into());
        }
        hasher.update(&buf[..n]);
    }
}

/// Copies `path` from the console to `dest`.
///
/// `dest` appears only once the whole file has been written and verified, and
/// an existing `dest` is never replaced. On any error nothing is left behind.
pub fn download<R: Remote>(
    remote: &mut R,
    path: &str,
    dest: &Path,
    options: Options,
) -> Result<Report, DownloadError> {
    assert!(options.chunk_len > 0, "chunk_len must not be zero");
    let retries = options.max_retries;

    if dest.try_exists()? {
        return Err(DownloadError::DestinationExists);
    }
    let dir = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };

    let before: Meta = retrying(remote, retries, |r| r.stat(path))?;
    let mut temp = tempfile::Builder::new().prefix(".nxbridge-").tempfile_in(dir)?;
    let mut buf = vec![0u8; options.chunk_len];
    let mut offset = 0u64;
    let mut received = Sha256::new();

    while offset < before.len {
        let want = (before.len - offset).min(buf.len() as u64) as usize;
        let n = retrying(remote, retries, |r| r.read_at(path, offset, &mut buf[..want]))?;
        if n == 0 {
            // Shorter than announced.
            return Err(DownloadError::SourceChanged);
        }
        received.update(&buf[..n]);
        temp.write_all(&buf[..n])?;
        offset += n as u64;
    }

    if retrying(remote, retries, |r| r.stat(path))? != before {
        return Err(DownloadError::SourceChanged);
    }

    // Every read was checked on arrival; this checks what was stored.
    temp.as_file().sync_all()?;
    let actual = hash_file(temp.as_file_mut(), &mut buf)?;
    if actual != Digest::from(received.finalize()) {
        return Err(DownloadError::Corrupt);
    }

    temp.persist_noclobber(dest).map_err(|e| match e.error.kind() {
        io::ErrorKind::AlreadyExists => DownloadError::DestinationExists,
        _ => DownloadError::Local(e.error),
    })?;
    Ok(Report { len: before.len, sha256: actual })
}
