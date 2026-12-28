use std::io::{self, Read, Write};

use crate::frame::{Frame, Kind, MAGIC, MAX_READ, VERSION, read_frame, write_frame};
use crate::{Digest, Meta, Remote, RemoteError};

const STATUS_OK: u16 = 0;
const STATUS_NOT_FOUND: u16 = 1;
const MAX_MESSAGE: usize = 256;

/// Opens authenticated connections to one console.
///
/// Streams must have read and write timeouts, so that a console that goes
/// silent is noticed.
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
        let mut stream = self.stream.take().ok_or(RemoteError::Disconnected)?;
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);

        write_frame(&mut stream, &Frame { id, kind, reply: false, payload }).map_err(from_io)?;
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
        if status == STATUS_NOT_FOUND {
            return Err(RemoteError::NotFound);
        }
        let text = String::from_utf8_lossy(&body[..body.len().min(MAX_MESSAGE)]);
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        Err(RemoteError::Failed(format!("{text} (code {status})")))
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
        let body = self.request(Kind::Stat, path.into(), 16..=16)?;
        Ok(Meta {
            len: u64::from_le_bytes(body[..8].try_into().unwrap()),
            version: u64::from_le_bytes(body[8..].try_into().unwrap()),
        })
    }

    fn read_at(&mut self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, RemoteError> {
        let want = buf.len().min(MAX_READ);
        let mut payload = offset.to_le_bytes().to_vec();
        payload.extend_from_slice(&(want as u32).to_le_bytes());
        payload.extend_from_slice(path.as_bytes());
        let body = self.request(Kind::Read, payload, 0..=want)?;
        buf[..body.len()].copy_from_slice(&body);
        Ok(body.len())
    }

    fn sha256(&mut self, path: &str) -> Result<Digest, RemoteError> {
        let body = self.request(Kind::Sha256, path.into(), 32..=32)?;
        Ok(body.try_into().unwrap())
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.stream = None;
        self.stream = Some(self.connector.connect().map_err(from_io)?);
        self.hello()
    }
}
