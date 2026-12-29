use std::collections::VecDeque;
use std::io::{self, Read, Write};

use crate::frame::{Frame, Kind, MAGIC, MAX_PAYLOAD, MAX_READ, VERSION, read_frame, write_frame};
use sha2::{Digest as _, Sha256};

use crate::{
    ChangeSaves, Committed, Digest, Entry, Environment, MAX_SAVES, Meta, Move, Page, Remote, RemoteError,
    SaveChange, SaveId, SaveInfo, SaveKind, SaveRoom, Saves, Store, Subject, System, TrashItem, TrashPage,
    Volume,
};

const STATUS_OK: u16 = 0;
const STATUS_NOT_FOUND: u16 = 1;
const STATUS_CHANGED: u16 = 2;
const STATUS_ALREADY_EXISTS: u16 = 3;
const STATUS_NO_SPACE: u16 = 4;
const STATUS_CORRUPT: u16 = 5;
const STATUS_BUSY: u16 = 8;
const STATUS_NO_SAVES: u16 = 9;
const STATUS_UNKNOWN: u16 = 10;
const STATUS_PARTIAL: u16 = 11;
const STATUS_NOT_EMPTY: u16 = 12;
/// How many parts of a file are asked for in advance. The console answers one
/// after the other, so this has to cover only the way there and back. All of
/// the requests must fit into its receive buffer.
const MAX_WAITING: usize = 4;
const MAX_MESSAGE: usize = 256;
const DIGEST_LEN: usize = size_of::<Digest>();
/// Longest name in UTF-16 units on FAT32 and exFAT.
const MAX_NAME_UTF16: usize = 255;

/// Opens authenticated connections to one console.
///
/// Streams must have read and write timeouts, so that a console that goes
/// silent is noticed. A busy console can take more than ten seconds to answer.
pub trait Connect {
    type Stream: Read + Write;
    fn connect(&mut self) -> io::Result<Self::Stream>;
}

/// Speaks the NX Bridge protocol over connections from `C`.
pub struct Client<C: Connect> {
    connector: C,
    stream: Option<C::Stream>,
    next_id: u32,
}

fn protocol_error(why: &str) -> RemoteError {
    RemoteError::Failed(format!("unexpected reply: {why}"))
}

fn from_io(e: io::Error) -> RemoteError {
    match e.kind() {
        // Retrying cannot help with a peer that breaks the protocol.
        io::ErrorKind::InvalidData => protocol_error(&e.to_string()),
        _ => RemoteError::Disconnected,
    }
}

/// Splits `n` bytes off the front of `body`.
fn take<'a>(body: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = body.split_at_checked(n)?;
    *body = tail;
    Some(head)
}

fn take_u64(body: &mut &[u8]) -> Option<u64> {
    Some(u64::from_le_bytes(take(body, 8)?.try_into().unwrap()))
}

/// A name must stay inside its folder whatever it is joined to.
fn is_safe_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\', ':', '\0'])
        && name.encode_utf16().count() <= MAX_NAME_UTF16
}

fn take_meta(body: &mut &[u8]) -> Option<Meta> {
    Some(Meta { len: take_u64(body)?, version: take_u64(body)?, modified: take_u64(body)? })
}

/// Decodes one entry: flags (bit 0 set for a folder), length, version, time of
/// modification, name length as `u16`, name in UTF-8.
fn take_entry(body: &mut &[u8]) -> Option<Entry> {
    let flags = take(body, 1)?[0];
    let meta = take_meta(body)?;
    let name_len = u16::from_le_bytes(take(body, 2)?.try_into().unwrap());
    let name = std::str::from_utf8(take(body, name_len.into())?).ok()?;
    (flags <= 1 && is_safe_name(name)).then(|| Entry { name: name.into(), is_dir: flags == 1, meta })
}

fn decode_page(mut body: &[u8]) -> Option<Page> {
    let total = u32::from_le_bytes(take(&mut body, 4)?.try_into().unwrap());
    let mut entries = Vec::new();
    while !body.is_empty() {
        entries.push(take_entry(&mut body)?);
    }
    Some(Page { total, entries })
}

fn is_safe_path(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|names| names.split('/').all(is_safe_name))
}

/// Decodes one item: id, reason (0 if unknown), flags (1 for a folder, 2 for one
/// that is partly deleted, 4 if the storage failed), length, time of removal, path length as `u16`, path in UTF-8.
fn take_trash_item(body: &mut &[u8]) -> Option<TrashItem> {
    let id = take_u64(body)?;
    let &[reason, flags] = take(body, 2)? else { return None };
    let (len, removed) = (take_u64(body)?, take_u64(body)?);
    let path_len = u16::from_le_bytes(take(body, 2)?.try_into().unwrap());
    let path = std::str::from_utf8(take(body, path_len.into())?).ok()?;
    let path = match reason {
        0 if path.is_empty() => None,
        b'D' | b'R' if is_safe_path(path) => Some(path.into()),
        _ => return None,
    };
    (flags <= 7).then_some(TrashItem {
        id,
        path,
        replaced: reason == b'R',
        is_dir: flags & 1 != 0,
        is_partial: flags & 2 != 0,
        is_unclear: flags & 4 != 0,
        len,
        removed,
    })
}

fn decode_trash_page(mut body: &[u8], first: u32) -> Option<TrashPage> {
    let next = u32::from_le_bytes(take(&mut body, 4)?.try_into().unwrap());
    // Otherwise the listing might never end.
    if next != 0 && next <= first {
        return None;
    }
    let changes = take_u64(&mut body)?;
    let mut items = Vec::new();
    while !body.is_empty() {
        items.push(take_trash_item(&mut body)?);
    }
    Some(TrashPage { next: (next != 0).then_some(next), items, changes })
}

impl<C: Connect> Client<C> {
    pub fn new(connector: C) -> Self {
        Self { connector, stream: None, next_id: 1 }
    }

    pub fn ping(&mut self) -> Result<(), RemoteError> {
        self.request(Kind::Ping, Vec::new(), 0..=0).map(drop)
    }

    /// Sends a request and returns the reply body, whose length must be in
    /// `expected`. Any failure other than an error status drops the connection.
    fn request(
        &mut self,
        kind: Kind,
        payload: Vec<u8>,
        expected: std::ops::RangeInclusive<usize>,
    ) -> Result<Vec<u8>, RemoteError> {
        let id = self.send(kind, payload)?;
        self.receive(id, kind, expected)
    }

    /// Sends a request and returns its id. The replies must be received in the
    /// order of the requests.
    fn send(&mut self, kind: Kind, payload: Vec<u8>) -> Result<u32, RemoteError> {
        let mut stream = self.stream.take().ok_or(RemoteError::Disconnected)?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        write_frame(&mut stream, &Frame { id, kind, reply: false, payload }).map_err(from_io)?;
        self.stream = Some(stream);
        Ok(id)
    }

    fn receive(
        &mut self,
        id: u32,
        kind: Kind,
        expected: std::ops::RangeInclusive<usize>,
    ) -> Result<Vec<u8>, RemoteError> {
        let mut stream = self.stream.take().ok_or(RemoteError::Disconnected)?;
        let mut reply = read_frame(&mut stream).map_err(from_io)?;
        if !reply.reply || reply.id != id || reply.kind != kind {
            return Err(protocol_error("it answers another request"));
        }
        let Some(status) = reply.payload.first_chunk::<2>().map(|b| u16::from_le_bytes(*b)) else {
            return Err(protocol_error("no status"));
        };
        let body = reply.payload.split_off(2);
        if status == STATUS_OK {
            if !expected.contains(&body.len()) {
                return Err(protocol_error("wrong length"));
            }
            self.stream = Some(stream);
            return Ok(body);
        }
        self.stream = Some(stream);
        match status {
            STATUS_NOT_FOUND => return Err(RemoteError::NotFound),
            STATUS_CHANGED => return Err(RemoteError::Changed),
            STATUS_ALREADY_EXISTS => return Err(RemoteError::AlreadyExists),
            STATUS_NO_SPACE => return Err(RemoteError::NoSpace),
            STATUS_CORRUPT => return Err(RemoteError::Corrupt),
            STATUS_BUSY => return Err(RemoteError::Busy),
            STATUS_NO_SAVES => return Err(RemoteError::NoSaves),
            STATUS_UNKNOWN => return Err(RemoteError::Unknown),
            STATUS_PARTIAL => return Err(RemoteError::Partial),
            STATUS_NOT_EMPTY => return Err(RemoteError::NotEmpty),
            _ => {}
        }
        let text = String::from_utf8_lossy(&body[..body.len().min(MAX_MESSAGE)]);
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        Err(RemoteError::Failed(format!("{text} (code {status})")))
    }

    fn send_read(
        &mut self,
        kind: Kind,
        path: &str,
        version: u64,
        offset: u64,
        want: usize,
    ) -> Result<u32, RemoteError> {
        let mut payload = version.to_le_bytes().to_vec();
        payload.extend_from_slice(&offset.to_le_bytes());
        payload.extend_from_slice(&(want as u32).to_le_bytes());
        payload.extend_from_slice(path.as_bytes());
        self.send(kind, payload)
    }

    fn receive_read(&mut self, kind: Kind, id: u32, buf: &mut [u8]) -> Result<usize, RemoteError> {
        let body = self.receive(id, kind, DIGEST_LEN..=DIGEST_LEN + buf.len())?;
        let (digest, data) = body.split_at(DIGEST_LEN);
        if Sha256::digest(data)[..] != *digest {
            return Err(RemoteError::Corrupt);
        }
        buf[..data.len()].copy_from_slice(data);
        Ok(data.len())
    }

    /// Fills `buf`, asking for several parts in advance.
    fn read_parts(
        &mut self,
        kind: Kind,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        let len = buf.len();
        let mut starts = (0..len).step_by(MAX_READ);
        let mut waiting = VecDeque::new();
        let mut done = 0;
        let mut result = Ok(());
        loop {
            while waiting.len() < MAX_WAITING && result.is_ok() {
                let Some(start) = starts.next() else { break };
                let end = len.min(start + MAX_READ);
                match self.send_read(kind, path, version, offset + start as u64, end - start) {
                    Ok(id) => waiting.push_back((id, start, end)),
                    Err(e) => result = Err(e),
                }
            }
            // After a failure too, as the console answers all of them.
            let Some((id, start, end)) = waiting.pop_front() else { break };
            match self.receive_read(kind, id, &mut buf[start..end]) {
                // Nothing counts that comes after a gap.
                Ok(n) if result.is_ok() && done == start => done += n,
                Ok(_) => {}
                Err(e) => result = result.and(Err(e)),
            }
        }
        match result {
            Err(RemoteError::Disconnected) if done > 0 => Ok(done),
            result => result.map(|()| done),
        }
    }

    fn hello(&mut self) -> Result<(), RemoteError> {
        let mut payload = MAGIC.to_vec();
        payload.extend_from_slice(&VERSION.to_le_bytes());
        let body = self.request(Kind::Hello, payload, 6..=6)?;
        if body[..4] != MAGIC || body[4..] != VERSION.to_le_bytes() {
            self.stream = None;
            return Err(RemoteError::Failed("the console runs an incompatible version".into()));
        }
        Ok(())
    }
}

impl<C: Connect> Remote for Client<C> {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        let body = self.request(Kind::Stat, path.into(), 24..=24)?;
        Ok(take_meta(&mut &body[..]).unwrap())
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        let body = self.request(Kind::Volume, Vec::new(), 16..=16)?;
        let mut body = &body[..];
        Ok(Volume { total: take_u64(&mut body).unwrap(), free: take_u64(&mut body).unwrap() })
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        let want = buf.len().min(MAX_READ);
        let id = self.send_read(Kind::Read, path, version, offset, want)?;
        self.receive_read(Kind::Read, id, &mut buf[..want])
    }

    fn read_range(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.read_parts(Kind::Read, path, version, offset, buf)
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        let payload = [&first.to_le_bytes(), path.as_bytes()].concat();
        let body = self.request(Kind::List, payload, 4..=MAX_PAYLOAD)?;
        decode_page(&body).ok_or_else(|| {
            self.stream = None;
            protocol_error("bad folder listing")
        })
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.stream = None;
        self.stream = Some(self.connector.connect().map_err(from_io)?);
        self.hello()
    }
}

/// Flags of a request to move something.
const MOVES_FOLDER: u8 = 1;
const MOVE_REPLACES: u8 = 2;
const MOVE_RESPELLS: u8 = 4;

/// Whether it is a folder, and the version if it is a file.
fn words_of(what: Subject) -> (u8, u64) {
    match what {
        Subject::Folder => (MOVES_FOLDER, 0),
        Subject::File(version) => (0, version),
    }
}

impl<C: Connect> Store for Client<C> {
    fn ticket(&mut self) -> Result<u64, RemoteError> {
        let body = self.request(Kind::Ticket, Vec::new(), 8..=8)?;
        Ok(u64::from_le_bytes(body.try_into().unwrap()))
    }

    fn begin(&mut self, path: &str, len: u64, modified: u64) -> Result<u64, RemoteError> {
        let payload = [&len.to_le_bytes(), &modified.to_le_bytes(), path.as_bytes()].concat();
        let body = self.request(Kind::Begin, payload, 8..=8)?;
        Ok(u64::from_le_bytes(body.try_into().unwrap()))
    }

    fn begin_replacing(
        &mut self,
        path: &str,
        version: u64,
        len: u64,
        modified: u64,
    ) -> Result<u64, RemoteError> {
        let payload =
            [&len.to_le_bytes(), &modified.to_le_bytes(), &version.to_le_bytes(), path.as_bytes()].concat();
        let body = self.request(Kind::Replace, payload, 8..=8)?;
        Ok(u64::from_le_bytes(body.try_into().unwrap()))
    }

    fn create_dir(&mut self, ticket: u64, path: &str) -> Result<(), RemoteError> {
        let payload = [&ticket.to_le_bytes(), path.as_bytes()].concat();
        self.request(Kind::CreateDir, payload, 0..=0).map(drop)
    }

    fn rename(
        &mut self,
        ticket: u64,
        from: &str,
        what: Subject,
        to: &str,
        how: Move,
    ) -> Result<Option<u64>, RemoteError> {
        let Ok(from_len) = u16::try_from(from.len()) else {
            return Err(RemoteError::Failed("the path is too long".into()));
        };
        let (is_dir, version) = words_of(what);
        let (how, old_version) = match how {
            Move::ToFree => (0, 0),
            Move::Replacing(version) => (MOVE_REPLACES, version),
            Move::Respelling => (MOVE_RESPELLS, 0),
        };
        let payload = [
            &ticket.to_le_bytes()[..],
            &[is_dir | how],
            &version.to_le_bytes(),
            &old_version.to_le_bytes(),
            &from_len.to_le_bytes(),
            from.as_bytes(),
            to.as_bytes(),
        ];
        let body = self.request(Kind::Move, payload.concat(), 8..=8)?;
        Ok(take_u64(&mut &body[..]).filter(|id| *id != 0))
    }

    fn trash(&mut self, ticket: u64, path: &str, what: Subject) -> Result<u64, RemoteError> {
        let (is_dir, version) = words_of(what);
        let payload =
            [&ticket.to_le_bytes()[..], &[is_dir], &version.to_le_bytes(), path.as_bytes()].concat();
        let body = self.request(Kind::Trash, payload, 8..=8)?;
        Ok(u64::from_le_bytes(body.try_into().unwrap()))
    }

    fn trash_page(&mut self, first: u32) -> Result<TrashPage, RemoteError> {
        let body = self.request(Kind::TrashList, first.to_le_bytes().into(), 12..=MAX_PAYLOAD)?;
        decode_trash_page(&body, first).ok_or_else(|| {
            self.stream = None;
            protocol_error("bad listing of the trash")
        })
    }

    fn restore(&mut self, ticket: u64, id: u64, path: &str) -> Result<(), RemoteError> {
        let payload = [&ticket.to_le_bytes(), &id.to_le_bytes(), path.as_bytes()].concat();
        self.request(Kind::Restore, payload, 0..=0).map(drop)
    }

    fn purge(&mut self, ticket: u64, id: u64) -> Result<(), RemoteError> {
        let payload = [ticket.to_le_bytes(), id.to_le_bytes()].concat();
        self.request(Kind::Purge, payload, 0..=0).map(drop)
    }

    fn stored(&mut self, id: u64) -> Result<u64, RemoteError> {
        let body = self.request(Kind::Stored, id.to_le_bytes().into(), 8..=8)?;
        Ok(u64::from_le_bytes(body.try_into().unwrap()))
    }

    fn append(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), RemoteError> {
        assert!(data.len() <= MAX_READ, "too much data for one request");
        let digest = Sha256::digest(data);
        let payload = [&id.to_le_bytes(), &offset.to_le_bytes(), &digest[..], data].concat();
        self.request(Kind::Append, payload, 0..=0).map(drop)
    }

    fn check(&mut self, id: u64, offset: u64, len: u32) -> Result<Digest, RemoteError> {
        let payload = [&id.to_le_bytes()[..], &offset.to_le_bytes(), &len.to_le_bytes()].concat();
        let body = self.request(Kind::Check, payload, DIGEST_LEN..=DIGEST_LEN)?;
        Ok(body.try_into().unwrap())
    }

    fn digest(&mut self, path: &str, version: u64, offset: u64, len: u32) -> Result<Digest, RemoteError> {
        let payload =
            [&version.to_le_bytes()[..], &offset.to_le_bytes(), &len.to_le_bytes(), path.as_bytes()].concat();
        let body = self.request(Kind::Digest, payload, DIGEST_LEN..=DIGEST_LEN)?;
        Ok(body.try_into().unwrap())
    }

    fn commit(&mut self, id: u64) -> Result<Committed, RemoteError> {
        let body = self.request(Kind::Commit, id.to_le_bytes().into(), 8..=32)?;
        let mut body = &body[..];
        let old = take_u64(&mut body).filter(|id| *id != 0);
        Ok(Committed { meta: take_meta(&mut body), old })
    }

    fn abort(&mut self, id: u64) -> Result<(), RemoteError> {
        self.request(Kind::Abort, id.to_le_bytes().into(), 0..=0).map(drop)
    }
}

/// Decodes one save: its id as in [`put_save`], then its size.
fn take_save(body: &mut &[u8]) -> Option<SaveInfo> {
    let title = take_u64(body)?;
    let user = u128::from_le_bytes(take(body, 16)?.try_into().unwrap());
    let kind = SaveKind::from_byte(take(body, 1)?[0])?;
    let index = u16::from_le_bytes(take(body, 2)?.try_into().unwrap());
    Some(SaveInfo { id: SaveId { title, user, kind, index }, size: take_u64(body)? })
}

fn put_save(save: &SaveId) -> Vec<u8> {
    let kind = [save.kind as u8];
    [&save.title.to_le_bytes()[..], &save.user.to_le_bytes(), &kind, &save.index.to_le_bytes()].concat()
}

/// Decodes an entry of a folder in a save: 1 for a folder or 0, length, name
/// length as `u16`, name in UTF-8.
fn take_save_entry(body: &mut &[u8], revision: u64) -> Option<Entry> {
    let flags = take(body, 1)?[0];
    let len = take_u64(body)?;
    let name_len = u16::from_le_bytes(take(body, 2)?.try_into().unwrap());
    let name = std::str::from_utf8(take(body, name_len.into())?).ok()?;
    let meta = Meta { len, version: revision, modified: 0 };
    (flags <= 1 && is_safe_name(name)).then(|| Entry { name: name.into(), is_dir: flags == 1, meta })
}

/// Decodes a page, which starts with where the next one does, or 0 at the end.
fn decode_save_page<T>(
    mut body: &[u8],
    first: u32,
    take_item: impl Fn(&mut &[u8]) -> Option<T>,
    items: &mut Vec<T>,
) -> Option<Option<u32>> {
    let next = u32::from_le_bytes(take(&mut body, 4)?.try_into().unwrap());
    // Otherwise the listing might never end.
    if next != 0 && (next <= first || body.is_empty()) {
        return None;
    }
    while !body.is_empty() {
        items.push(take_item(&mut body)?);
    }
    Some((next != 0).then_some(next))
}

impl<C: Connect> Client<C> {
    /// Collects all pages of a listing in one go.
    fn save_pages<T>(
        &mut self,
        kind: Kind,
        path: &str,
        limit: usize,
        take_item: impl Fn(&mut &[u8]) -> Option<T>,
    ) -> Result<Vec<T>, RemoteError> {
        let mut items = Vec::new();
        let mut first = 0u32;
        loop {
            let payload = [&first.to_le_bytes(), path.as_bytes()].concat();
            let body = self.request(kind, payload, 4..=MAX_PAYLOAD)?;
            let Some(next) = decode_save_page(&body, first, &take_item, &mut items) else {
                self.stream = None;
                return Err(protocol_error("bad listing"));
            };
            if items.len() > limit {
                return Err(RemoteError::Failed("there are too many entries".into()));
            }
            match next {
                Some(next) => first = next,
                None => return Ok(items),
            }
        }
    }
}

impl<C: Connect> Saves for Client<C> {
    fn system(&mut self) -> Result<System, RemoteError> {
        let body = self.request(Kind::SaveInfo, Vec::new(), 18..=18)?;
        let number = |at: usize| u64::from_le_bytes(body[at..at + 8].try_into().unwrap());
        let environment = match (body[0], body[1]) {
            (1, 0) => Environment::SysMmc,
            (2, 0) => Environment::EmuMmc(None),
            (2, 1) => Environment::EmuMmc(Some(number(2))),
            _ => return Err(RemoteError::Failed("the console does not know which system it runs".into())),
        };
        Ok(System { environment, run: number(10) })
    }

    fn saves(&mut self) -> Result<Vec<SaveInfo>, RemoteError> {
        self.save_pages(Kind::SaveList, "", MAX_SAVES, take_save)
    }

    fn open_save(&mut self, save: &SaveId) -> Result<u64, RemoteError> {
        let body = self.request(Kind::SaveOpen, put_save(save), 8..=8)?;
        Ok(u64::from_le_bytes(body.try_into().unwrap()))
    }

    fn save_folder(&mut self, path: &str, revision: u64) -> Result<Vec<Entry>, RemoteError> {
        self.save_pages(Kind::SaveDir, path, crate::MAX_ENTRIES as usize, |body| {
            take_save_entry(body, revision)
        })
    }

    fn read_save(
        &mut self,
        path: &str,
        revision: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.read_parts(Kind::SaveRead, path, revision, offset, buf)
    }

    fn close_save(&mut self) -> Result<(), RemoteError> {
        self.request(Kind::SaveClose, Vec::new(), 0..=0).map(drop)
    }
}

impl<C: Connect> ChangeSaves for Client<C> {
    fn begin_changes(&mut self, save: &SaveId, revision: u64) -> Result<SaveRoom, RemoteError> {
        let payload = [&revision.to_le_bytes()[..], &put_save(save)].concat();
        let body = self.request(Kind::SaveBegin, payload, 24..=24)?;
        let mut body = &body[..];
        let mut number = || take_u64(&mut body).unwrap();
        Ok(SaveRoom { total: number(), step: number(), block: number() })
    }

    fn change_save(&mut self, change: SaveChange) -> Result<(), RemoteError> {
        let (what, path, number, data): (u8, &str, u64, &[u8]) = match change {
            SaveChange::Remove(path) => (1, path, 0, &[]),
            SaveChange::MakeFolder(path) => (2, path, 0, &[]),
            SaveChange::MakeFile(path, len) => (3, path, len, &[]),
            SaveChange::Write(path, offset, data) => (4, path, offset, data),
            SaveChange::Commit => (5, "", 0, &[]),
        };
        let path_len =
            u16::try_from(path.len()).map_err(|_| RemoteError::Failed("the path is too long".into()))?;
        let payload =
            [&[what][..], &number.to_le_bytes(), &path_len.to_le_bytes(), path.as_bytes(), data].concat();
        self.request(Kind::SaveChange, payload, 0..=0).map(drop)
    }
}
