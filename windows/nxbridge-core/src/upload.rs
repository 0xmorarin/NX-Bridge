use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

use sha2::{Digest as _, Sha256};

use crate::download::retrying;
use crate::frame::MAX_READ;
use crate::{Digest, Meta, RemoteError, Report, Store};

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

/// What a file on the console contained at some time.
///
/// Its [version](crate::Meta::version) alone does not tell whether it is still
/// the same: the console's file system stores times in steps of two seconds, and
/// programs there can set them as they like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    version: u64,
    len: u64,
    /// Checksums of blocks of `CHECK_LEN`.
    blocks: Vec<Digest>,
}

impl Known {
    /// Has the console read all of the file at `path`.
    pub fn read<S: Store>(remote: &mut S, path: &str, max_retries: u32) -> Result<Self, RemoteError> {
        let meta = retrying(remote, max_retries, |r| r.stat(path))?;
        let mut known = Self::nothing_of(meta);
        while known.read_next(remote, path, max_retries)? {}
        Ok(known)
    }

    /// To be completed with [`read_next`](Self::read_next).
    pub fn nothing_of(meta: Meta) -> Self {
        Self { version: meta.version, len: meta.len, blocks: Vec::new() }
    }

    /// Has the console read the next part. Returns whether there was one.
    pub fn read_next<S: Store>(
        &mut self,
        remote: &mut S,
        path: &str,
        max_retries: u32,
    ) -> Result<bool, RemoteError> {
        let Some((start, n)) = blocks_of(self.len).nth(self.blocks.len()) else { return Ok(false) };
        self.blocks.push(retrying(remote, max_retries, |r| r.digest(path, self.version, start, n))?);
        Ok(true)
    }

    /// Fails with [`RemoteError::Changed`] if a block is not the same any more.
    /// Returns whether there is such a block.
    fn compare<S: Store>(
        &self,
        remote: &mut S,
        path: &str,
        block: usize,
        max_retries: u32,
    ) -> Result<bool, RemoteError> {
        let Some((start, n)) = blocks_of(self.len).nth(block) else { return Ok(false) };
        match retrying(remote, max_retries, |r| r.digest(path, self.version, start, n))? {
            digest if digest == self.blocks[block] => Ok(true),
            _ => Err(RemoteError::Changed),
        }
    }
}

/// Start and length of each block of a file with `len` bytes.
fn blocks_of(len: u64) -> impl Iterator<Item = (u64, u32)> {
    let size = CHECK_LEN as u64;
    (0..len.div_ceil(size)).map(move |i| (i * size, (len - i * size).min(size) as u32))
}

/// Like [`upload`], but takes the place of the file that exists at `path`, if it
/// still contains what is `known` of it. The old file stays until the new one is
/// complete, and moves to the console's trash then.
///
/// It is compared right before that. Should a program on the console change it
/// in the moment between, what it wrote is in the trash.
pub fn replace<S: Store>(
    remote: &mut S,
    source: &Path,
    path: &str,
    known: &Known,
    max_retries: u32,
) -> Result<Report, UploadError> {
    send(remote, source, path, Some(known), max_retries)
}

fn send<S: Store>(
    remote: &mut S,
    source: &Path,
    path: &str,
    old: Option<&Known>,
    max_retries: u32,
) -> Result<Report, UploadError> {
    let mut file = open(source)?;
    let before = file.metadata()?;
    let modified = before.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
    let modified = modified.map_or(0, |d| d.as_secs());

    let mut sending = Sending::begin(remote, path, before.len(), modified, old.cloned(), max_retries)?;
    let result = transfer(remote, &mut file, &mut sending).and_then(|()| {
        let after = file.metadata()?;
        if (after.len(), after.modified().ok()) != (before.len(), before.modified().ok()) {
            return Err(UploadError::SourceChanged);
        }
        while sending.prepare(remote)? {}
        sending.commit(remote)
    });
    if result.is_err() {
        sending.abort(remote);
    }
    result
}

/// Sends the content.
fn transfer<S: Store>(remote: &mut S, file: &mut File, sending: &mut Sending) -> Result<(), UploadError> {
    let mut buf = vec![0u8; MAX_READ.min(sending.len.try_into().unwrap_or(MAX_READ))];
    while sending.sent < sending.len {
        let chunk = &mut buf[..(sending.len - sending.sent).min(MAX_READ as u64) as usize];
        file.read_exact(chunk)?;
        sending.append(remote, chunk)?;
    }
    Ok(())
}

/// A file on its way to the console, in steps that each take only a moment.
///
/// After [`begin`](Self::begin), all of the content is given to
/// [`append`](Self::append), then [`prepare`](Self::prepare) is called until it
/// returns `false`, and then [`commit`](Self::commit). Until that nothing can be
/// seen at the path. If a step fails, only [`abort`](Self::abort) is left.
pub struct Sending {
    id: u64,
    path: String,
    len: u64,
    old: Option<Known>,
    max_retries: u32,
    sent: u64,
    whole: Sha256,
    block: Sha256,
    blocks: Vec<Digest>,
    checked: usize,
    compared: usize,
}

impl Sending {
    /// `old` is the file that is replaced, if there is one.
    pub fn begin<S: Store>(
        remote: &mut S,
        path: &str,
        len: u64,
        modified: u64,
        old: Option<Known>,
        max_retries: u32,
    ) -> Result<Self, UploadError> {
        let id = retrying(remote, max_retries, |r| match &old {
            None => r.begin(path, len, modified),
            Some(known) => r.begin_replacing(path, known.version, len, modified),
        })?;
        Ok(Self {
            id,
            path: path.into(),
            len,
            old,
            max_retries,
            sent: 0,
            whole: Sha256::new(),
            block: Sha256::new(),
            blocks: Vec::new(),
            checked: 0,
            compared: 0,
        })
    }

    pub fn sent(&self) -> u64 {
        self.sent
    }

    /// Sends the next part of the content.
    pub fn append<S: Store>(&mut self, remote: &mut S, mut data: &[u8]) -> Result<(), RemoteError> {
        assert!(data.len() as u64 <= self.len - self.sent, "more data than announced");
        while !data.is_empty() {
            let left = CHECK_LEN - (self.sent % CHECK_LEN as u64) as usize;
            let (chunk, rest) = data.split_at(data.len().min(MAX_READ).min(left));
            self.append_chunk(remote, chunk)?;
            data = rest;
        }
        Ok(())
    }

    fn append_chunk<S: Store>(&mut self, remote: &mut S, chunk: &[u8]) -> Result<(), RemoteError> {
        self.whole.update(chunk);
        self.block.update(chunk);
        let (id, offset, path) = (self.id, self.sent, &self.path);
        let end = offset + chunk.len() as u64;
        let mut first = true;
        retrying(remote, self.max_retries, |r| {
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
        self.sent = end;
        if end.is_multiple_of(CHECK_LEN as u64) || end == self.len {
            self.blocks.push(self.block.finalize_reset().into());
        }
        Ok(())
    }

    /// Checks a part of what the console stored, or that the old file is still
    /// the same. Returns whether there may be more to do.
    pub fn prepare<S: Store>(&mut self, remote: &mut S) -> Result<bool, UploadError> {
        assert_eq!(self.sent, self.len, "something is missing");
        if let Some((start, n)) = blocks_of(self.len).nth(self.checked) {
            if retrying(remote, self.max_retries, |r| r.check(self.id, start, n))?
                != self.blocks[self.checked]
            {
                return Err(UploadError::Corrupt);
            }
            self.checked += 1;
            return Ok(true);
        }
        let Some(old) = &self.old else { return Ok(false) };
        let is_more = old.compare(remote, &self.path, self.compared, self.max_retries)?;
        self.compared += usize::from(is_more);
        Ok(is_more)
    }

    /// Makes the file appear at its path.
    pub fn commit<S: Store>(&mut self, remote: &mut S) -> Result<Report, UploadError> {
        assert_eq!(self.checked, self.blocks.len(), "not checked");
        let report = Report { len: self.len, sha256: self.whole.clone().finalize().into() };
        commit(remote, self.id, &self.path, &report, self.max_retries)?;
        Ok(report)
    }

    /// What is known of the file after the commit.
    pub fn known<S: Store>(self, remote: &mut S) -> Result<Known, RemoteError> {
        let meta = retrying(remote, self.max_retries, |r| r.stat(&self.path))?;
        if meta.len != self.len {
            return Err(RemoteError::Changed);
        }
        Ok(Known { version: meta.version, len: self.len, blocks: self.blocks })
    }

    /// Discards what was sent. The console also clears out what is left behind.
    pub fn abort<S: Store>(self, remote: &mut S) {
        let _ = remote.abort(self.id);
    }
}

fn commit<S: Store>(
    remote: &mut S,
    id: u64,
    path: &str,
    sent: &Report,
    max_retries: u32,
) -> Result<(), RemoteError> {
    let mut tries = 0;
    let result = retrying(remote, max_retries, |r| {
        tries += 1;
        r.commit(id)
    });
    // If the reply was lost, the file may be in place already. The console
    // knows that unless it was restarted. Then only the content can tell.
    if tries > 1 && result == Err(RemoteError::NotFound) {
        return confirm(remote, path, sent, max_retries);
    }
    result
}

/// Reads the file at `path` back and checks that it is what was sent. Its
/// length and version are not enough: the file from before can have the same.
fn confirm<S: Store>(remote: &mut S, path: &str, sent: &Report, max_retries: u32) -> Result<(), RemoteError> {
    let mismatch = || RemoteError::Failed(format!("could not confirm that {path} was stored"));
    let meta = retrying(remote, max_retries, |r| r.stat(path))?;
    if meta.len != sent.len {
        return Err(mismatch());
    }
    let mut buf = vec![0u8; MAX_READ.min(sent.len.try_into().unwrap_or(MAX_READ))];
    let mut whole = Sha256::new();
    let mut offset = 0u64;
    while offset < sent.len {
        let n = retrying(remote, max_retries, |r| r.read_at(path, meta.version, offset, &mut buf))?;
        if n == 0 {
            return Err(mismatch());
        }
        whole.update(&buf[..n]);
        offset += n as u64;
    }
    let digest: Digest = whole.finalize().into();
    if (offset, digest) == (sent.len, sent.sha256) { Ok(()) } else { Err(mismatch()) }
}
