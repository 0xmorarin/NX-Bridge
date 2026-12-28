use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

use sha2::{Digest as _, Sha256};

use crate::download::retrying;
use crate::frame::MAX_READ;
use crate::{Digest, RemoteError, Report, Store};

/// How much the console reads back at a time. Small enough to answer quickly;
/// one checksum is kept in memory for each block.
const CHECK_LEN: usize = 1024 * 1024;
const _: () = assert!(CHECK_LEN.is_multiple_of(MAX_READ));

#[derive(Debug)]
pub enum UploadError {
    Remote(RemoteError),
    Local(io::Error),
    /// The console already has a file there. It has not been touched.
    DestinationExists,
    /// The file changed on this computer during the transfer.
    SourceChanged,
    /// What the console stored does not match the file.
    Corrupt,
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Remote(e) => e.fmt(f),
            Self::Local(e) => write!(f, "could not read the file: {e}"),
            Self::DestinationExists => f.write_str("the destination already exists"),
            Self::SourceChanged => f.write_str("the file changed during the transfer"),
            Self::Corrupt => f.write_str("the file stored on the console does not match the original"),
        }
    }
}

impl std::error::Error for UploadError {}

impl From<RemoteError> for UploadError {
    fn from(e: RemoteError) -> Self {
        match e {
            RemoteError::AlreadyExists => Self::DestinationExists,
            e => Self::Remote(e),
        }
    }
}

impl From<io::Error> for UploadError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::UnexpectedEof => Self::SourceChanged,
            _ => Self::Local(e),
        }
    }
}

/// Opens a file so that, on Windows, nothing else can write to it meanwhile.
fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options.open(path)
}

/// Copies the file `source` to `path` on the console.
///
/// The file appears at `path` only once all of it has been stored and read
/// back correctly, and an existing file is never replaced.
pub fn upload<S: Store>(
    remote: &mut S,
    source: &Path,
    path: &str,
    max_retries: u32,
) -> Result<Report, UploadError> {
    send(remote, source, path, None, max_retries)
}

/// Like [`upload`], but takes the place of the file that exists at `path` and
/// has the given [version](crate::Meta::version). The old file stays until the
/// new one is complete, and moves to the console's trash then.
pub fn replace<S: Store>(
    remote: &mut S,
    source: &Path,
    path: &str,
    version: u64,
    max_retries: u32,
) -> Result<Report, UploadError> {
    send(remote, source, path, Some(version), max_retries)
}

fn send<S: Store>(
    remote: &mut S,
    source: &Path,
    path: &str,
    old_version: Option<u64>,
    max_retries: u32,
) -> Result<Report, UploadError> {
    let mut file = open(source)?;
    let before = file.metadata()?;
    let modified = before.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
    let modified = modified.map_or(0, |d| d.as_secs());

    let id = retrying(remote, max_retries, |r| match old_version {
        None => r.begin(path, before.len(), modified),
        Some(version) => r.begin_replacing(path, version, before.len(), modified),
    })?;
    let result = transfer(remote, &mut file, id, path, before.len(), max_retries).and_then(|report| {
        let after = file.metadata()?;
        if (after.len(), after.modified().ok()) != (before.len(), before.modified().ok()) {
            return Err(UploadError::SourceChanged);
        }
        commit(remote, id, path, old_version, before.len(), max_retries)?;
        Ok(report)
    });
    if result.is_err() {
        // The console also clears out what is left behind.
        let _ = remote.abort(id);
    }
    result
}

/// Sends the content and has all of it checked.
fn transfer<S: Store>(
    remote: &mut S,
    file: &mut File,
    id: u64,
    path: &str,
    len: u64,
    max_retries: u32,
) -> Result<Report, UploadError> {
    let mut buf = vec![0u8; MAX_READ.min(len.try_into().unwrap_or(MAX_READ))];
    let mut whole = Sha256::new();
    let mut blocks: Vec<Digest> = Vec::new();
    let mut block = Sha256::new();
    let mut offset = 0u64;
    while offset < len {
        let chunk = &mut buf[..(len - offset).min(MAX_READ as u64) as usize];
        file.read_exact(chunk)?;
        whole.update(&*chunk);
        block.update(&*chunk);
        let end = offset + chunk.len() as u64;
        let mut first = true;
        retrying(remote, max_retries, |r| {
            // After a failure the data may or may not have arrived.
            if !std::mem::take(&mut first) {
                match r.stored(id)? {
                    at if at == end => return Ok(()),
                    at if at == offset => {}
                    _ => return Err(RemoteError::Failed(format!("lost part of {path}"))),
                }
            }
            r.append(id, offset, chunk)
        })?;
        offset = end;
        if offset.is_multiple_of(CHECK_LEN as u64) || offset == len {
            blocks.push(block.finalize_reset().into());
        }
    }

    for (i, expected) in blocks.iter().enumerate() {
        let start = i as u64 * CHECK_LEN as u64;
        let n = (len - start).min(CHECK_LEN as u64) as u32;
        if retrying(remote, max_retries, |r| r.check(id, start, n))? != *expected {
            return Err(UploadError::Corrupt);
        }
    }
    Ok(Report { len, sha256: whole.finalize().into() })
}

fn commit<S: Store>(
    remote: &mut S,
    id: u64,
    path: &str,
    old_version: Option<u64>,
    len: u64,
    max_retries: u32,
) -> Result<(), RemoteError> {
    let mut first = true;
    retrying(remote, max_retries, |r| {
        // If the reply was lost, the file may be in place already. Only a
        // commit makes the id disappear while the transfer is still wanted, or a
        // restart of the console, after which the old file is still there.
        if !std::mem::take(&mut first) && r.stored(id) == Err(RemoteError::NotFound) {
            return match r.stat(path)? {
                meta if meta.len == len && Some(meta.version) != old_version => Ok(()),
                _ => Err(RemoteError::Failed(format!("could not confirm that {path} was stored"))),
            };
        }
        r.commit(id)
    })
}
