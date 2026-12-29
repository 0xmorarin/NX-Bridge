//! Wire format shared by requests and replies.
//!
//! Every frame is a 12-byte header followed by the payload. All integers are
//! little-endian:
//!
//! | bytes | field                                   |
//! |-------|-----------------------------------------|
//! | 0..4  | payload length, at most [`MAX_PAYLOAD`] |
//! | 4..8  | request id, repeated in the reply       |
//! | 8     | kind                                    |
//! | 9     | 0 for a request, 1 for a reply          |
//! | 10..12| reserved, zero                          |

use std::io::{self, Read, Write};

pub const HEADER_LEN: usize = 12;
/// Most file data in one frame. A power of two keeps reads aligned.
pub const MAX_READ: usize = 64 * 1024;
/// Leaves room for what accompanies file data, such as its checksum.
pub const MAX_PAYLOAD: usize = MAX_READ + 64;
pub const MAGIC: [u8; 4] = *b"NXBR";
pub const VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Hello = 1,
    Ping = 2,
    Stat = 3,
    Read = 4,
    List = 5,
    Volume = 6,
    Begin = 7,
    Stored = 8,
    Append = 9,
    Check = 10,
    Commit = 11,
    Abort = 12,
    CreateDir = 13,
    Move = 14,
    Trash = 15,
    Replace = 16,
    TrashList = 17,
    Restore = 18,
    Purge = 19,
    Digest = 20,
    SaveInfo = 21,
    SaveList = 22,
    SaveOpen = 23,
    SaveDir = 24,
    SaveRead = 25,
    SaveClose = 26,
    Ticket = 27,
    /// These two only exist on consoles that were built for tests.
    SaveBegin = 28,
    SaveChange = 29,
}

impl Kind {
    const ALL: [Self; 29] = [
        Self::Hello,
        Self::Ping,
        Self::Stat,
        Self::Read,
        Self::List,
        Self::Volume,
        Self::Begin,
        Self::Stored,
        Self::Append,
        Self::Check,
        Self::Commit,
        Self::Abort,
        Self::CreateDir,
        Self::Move,
        Self::Trash,
        Self::Replace,
        Self::TrashList,
        Self::Restore,
        Self::Purge,
        Self::Digest,
        Self::SaveInfo,
        Self::SaveList,
        Self::SaveOpen,
        Self::SaveDir,
        Self::SaveRead,
        Self::SaveClose,
        Self::Ticket,
        Self::SaveBegin,
        Self::SaveChange,
    ];

    fn from_byte(b: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| *k as u8 == b)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub id: u32,
    pub kind: Kind,
    pub reply: bool,
    pub payload: Vec<u8>,
}

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

pub fn write_frame(w: &mut impl Write, frame: &Frame) -> io::Result<()> {
    if frame.payload.len() > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "payload too long"));
    }
    let mut out = Vec::with_capacity(HEADER_LEN + frame.payload.len());
    out.extend_from_slice(&(frame.payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&frame.id.to_le_bytes());
    out.extend_from_slice(&[frame.kind as u8, frame.reply as u8, 0, 0]);
    out.extend_from_slice(&frame.payload);
    w.write_all(&out)?;
    w.flush()
}

/// Reads one frame. A malformed frame gives `InvalidData`, after which the
/// stream position is meaningless and the connection must be dropped.
pub fn read_frame(r: &mut impl Read) -> io::Result<Frame> {
    let mut h = [0u8; HEADER_LEN];
    r.read_exact(&mut h)?;
    let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    // Checked before allocating.
    if len > MAX_PAYLOAD {
        return Err(invalid("payload too long"));
    }
    let kind = Kind::from_byte(h[8]).ok_or_else(|| invalid("unknown kind"))?;
    if h[9] > 1 || h[10] != 0 || h[11] != 0 {
        return Err(invalid("bad header"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Frame { id: u32::from_le_bytes(h[4..8].try_into().unwrap()), kind, reply: h[9] == 1, payload })
}
