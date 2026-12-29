use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

use sha2::{Digest as _, Sha256};

use crate::download::retrying;
use crate::frame::MAX_READ;
use crate::{Committed, Digest, Meta, Move, RemoteError, Report, Store, Subject, once};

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
    /// Not everything was compared that has to be before a file is stored.
    NotCompared,
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Remote(e) => e.fmt(f),
            Self::Local(e) => write!(f, "could not read the file: {e}"),
            Self::DestinationExists => f.write_str("the destination already exists"),
            Self::SourceChanged => f.write_str("the file changed during the transfer"),
            Self::Corrupt => f.write_str("the file stored on the console does not match the original"),
            Self::NotCompared => f.write_str("the files have not been compared completely"),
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

    pub fn version(&self) -> u64 {
        self.version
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

    fn is_complete(&self) -> bool {
        self.blocks.len() == blocks_of(self.len).count()
    }

    /// Whether both have the same content, whatever their versions are.
    pub fn has_same_content(&self, other: &Self) -> bool {
        self.is_complete() && (self.len, &self.blocks) == (other.len, &other.blocks)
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
/// still contains what is `known` of it. The old file stays until the new one has
/// been read back in its place. If that fails, it is in the console's trash.
///
/// It is compared right before that. Should a program on the console change it
/// in the moment between, it stays, and this fails.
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
        sending.commit(remote)?;
        while sending.confirm(remote)? {}
        Ok(())
    });
    match result {
        Ok(()) => Ok(sending.report()),
        Err(e) => {
            sending.abort(remote);
            Err(e)
        }
    }
}

/// Moves a file of which everything is `known` to where another one is, which has
/// the version `old`. That one is only deleted once the moved one has been read back
/// in its place. If that fails, the result is [`RemoteError::Unknown`], and the old
/// one is in the console's trash.
pub fn move_over<S: Store>(
    remote: &mut S,
    from: &str,
    known: &Known,
    to: &str,
    old: u64,
    max_retries: u32,
) -> Result<(), RemoteError> {
    let what = Subject::File(known.version);
    let old = once(remote, max_retries, |r, ticket| r.rename(ticket, from, what, to, Move::Replacing(old)))?;
    for block in 0..known.blocks.len() {
        known.compare(remote, to, block, max_retries).map_err(|_| RemoteError::Unknown)?;
    }
    forget_old(remote, old, max_retries);
    Ok(())
}

/// Deletes a file that was replaced. If that fails, it stays in the trash.
fn forget_old<S: Store>(remote: &mut S, old: Option<u64>, max_retries: u32) {
    if let Some(id) = old {
        let _ = once(remote, max_retries, |r, ticket| r.purge(ticket, id));
    }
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
/// seen at the path. Then [`confirm`](Self::confirm) is called until it returns
/// `false`. If a step fails, only [`abort`](Self::abort) is left.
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
    /// The new file, after the commit.
    stored: Option<Meta>,
    /// How much of it was compared there.
    confirmed: usize,
    /// The replaced file in the trash.
    replaced: Option<u64>,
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
        if old.as_ref().is_some_and(|old| !old.is_complete()) {
            return Err(UploadError::NotCompared);
        }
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
            stored: None,
            confirmed: 0,
            replaced: None,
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

    /// Makes the file appear at its path. The result is [`RemoteError::Unknown`] if
    /// nobody can tell whether it did.
    pub fn commit<S: Store>(&mut self, remote: &mut S) -> Result<(), UploadError> {
        let is_checked = self.sent == self.len && self.checked == blocks_of(self.len).count();
        if !is_checked || self.old.as_ref().is_some_and(|old| self.compared != old.blocks.len()) {
            return Err(UploadError::NotCompared);
        }
        let mut tries = 0;
        let result = retrying(remote, self.max_retries, |r| {
            tries += 1;
            r.commit(self.id)
        });
        self.stored = match result {
            // If the reply was lost, the file may be in place already. The console
            // knows that unless it was restarted. Then only the content can tell.
            Err(RemoteError::NotFound) if tries > 1 => Some(self.look_for(remote)?),
            Err(RemoteError::Disconnected) => return Err(RemoteError::Unknown.into()),
            result => {
                let Committed { meta, old } = result?;
                self.replaced = old;
                meta
            }
        };
        Ok(())
    }

    /// Compares a part of the file that is at the path now. Another program may have
    /// changed it already, and its length and version do not tell. Only after all
    /// of it was compared, the replaced file is deleted.
    ///
    /// Returns whether there may be more to do. If it is not what was sent, the
    /// result is [`RemoteError::Unknown`], and a replaced file stays in the trash.
    pub fn confirm<S: Store>(&mut self, remote: &mut S) -> Result<bool, RemoteError> {
        let Some(meta) = self.stored.filter(|m| m.len == self.len) else { return Err(RemoteError::Unknown) };
        let new = Known { version: meta.version, ..self.content() };
        if new
            .compare(remote, &self.path, self.confirmed, self.max_retries)
            .map_err(|_| RemoteError::Unknown)?
        {
            self.confirmed += 1;
            return Ok(true);
        }
        forget_old(remote, self.replaced.take(), self.max_retries);
        Ok(false)
    }

    /// What was sent, after all of it was confirmed.
    fn report(&self) -> Report {
        self.assert_confirmed();
        Report { len: self.len, sha256: self.whole.clone().finalize().into() }
    }

    fn assert_confirmed(&self) {
        assert!(self.stored.is_some() && self.confirmed == self.blocks.len(), "it was not compared");
    }

    /// Has the console read the file at the path, and compares it. Its length and
    /// version are not enough: the file from before can have the same.
    fn look_for<S: Store>(&self, remote: &mut S) -> Result<Meta, RemoteError> {
        let not_stored = || Err(RemoteError::Failed("the console was restarted before it was stored".into()));
        let found = match Known::read(remote, &self.path, self.max_retries) {
            Ok(found) => found,
            Err(RemoteError::NotFound) if self.old.is_none() => return not_stored(),
            Err(_) => return Err(RemoteError::Unknown),
        };
        if found.has_same_content(&self.content()) {
            return Ok(Meta { len: found.len, version: found.version, modified: 0 });
        }
        match &self.old {
            Some(old) if found.has_same_content(old) => not_stored(),
            _ => Err(RemoteError::Unknown),
        }
    }

    /// What the file contains, without a version.
    pub fn content(&self) -> Known {
        Known { version: 0, len: self.len, blocks: self.blocks.clone() }
    }

    /// What is known of the file after all of it was confirmed.
    pub fn known(self) -> Known {
        self.assert_confirmed();
        Known { version: self.stored.map_or(0, |m| m.version), ..self.content() }
    }

    /// Discards what was sent. The console also clears out what is left behind.
    pub fn abort<S: Store>(self, remote: &mut S) {
        let _ = remote.abort(self.id);
    }
}
