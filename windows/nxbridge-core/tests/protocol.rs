//! Runs the client against a stand-in console over real TCP connections.

use std::fs;
use std::io::{self, Cursor, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use nxbridge_core::frame::{Frame, HEADER_LEN, Kind, MAGIC, MAX_PAYLOAD, VERSION, read_frame, write_frame};
use nxbridge_core::{Client, Connect, DownloadError, Options, Remote, RemoteError, download};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

/// What the console does with the n-th request it receives, counting from 0.
enum Act {
    Answer,
    Drop,
    /// Send only the first bytes of the answer, then drop.
    Truncate(usize),
    /// Send these bytes instead.
    Raw(Vec<u8>),
    Silence,
}

type Script = dyn Fn(usize) -> Act + Send + Sync;

fn sample() -> Vec<u8> {
    (0..300_000u32).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn ok(body: &[u8]) -> Vec<u8> {
    [&0u16.to_le_bytes(), body].concat()
}

fn answer(req: &Frame, data: &[u8]) -> Vec<u8> {
    let exists = |path: &[u8]| path == b"/file.bin";
    let missing = 1u16.to_le_bytes().to_vec();
    match req.kind {
        Kind::Hello => ok(&[&MAGIC[..], &VERSION.to_le_bytes()].concat()),
        Kind::Ping => ok(&[]),
        Kind::Stat if exists(&req.payload) => {
            ok(&[(data.len() as u64).to_le_bytes(), 7u64.to_le_bytes()].concat())
        }
        Kind::Sha256 if exists(&req.payload) => ok(&Sha256::digest(data)),
        Kind::Read if exists(&req.payload[12..]) => {
            let offset = u64::from_le_bytes(req.payload[..8].try_into().unwrap()) as usize;
            let want = u32::from_le_bytes(req.payload[8..12].try_into().unwrap()) as usize;
            ok(&data[offset.min(data.len())..(offset + want).min(data.len())])
        }
        _ => missing,
    }
}

fn serve(mut s: TcpStream, data: &[u8], script: &Script, count: &AtomicUsize) -> io::Result<()> {
    loop {
        let req = read_frame(&mut s)?;
        let mut out = Vec::new();
        write_frame(
            &mut out,
            &Frame { id: req.id, kind: req.kind, reply: true, payload: answer(&req, data) },
        )?;
        match script(count.fetch_add(1, Ordering::SeqCst)) {
            Act::Answer => s.write_all(&out)?,
            Act::Drop => return s.shutdown(Shutdown::Both),
            Act::Truncate(n) => {
                s.write_all(&out[..n])?;
                return s.shutdown(Shutdown::Both);
            }
            Act::Raw(bytes) => s.write_all(&bytes)?,
            Act::Silence => {}
        }
    }
}

struct Tcp(SocketAddr);

impl Connect for Tcp {
    type Stream = TcpStream;
    fn connect(&mut self) -> io::Result<TcpStream> {
        let s = TcpStream::connect(self.0)?;
        s.set_read_timeout(Some(Duration::from_millis(500)))?;
        s.set_write_timeout(Some(Duration::from_millis(500)))?;
        s.set_nodelay(true)?;
        Ok(s)
    }
}

/// Starts a console and returns a client that has not connected yet.
fn console(script: impl Fn(usize) -> Act + Send + Sync + 'static) -> Client<Tcp> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (script, count): (Arc<Script>, _) = (Arc::new(script), Arc::new(AtomicUsize::new(0)));
    thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let (script, count) = (script.clone(), count.clone());
            thread::spawn(move || serve(s, &sample(), &*script, &count));
        }
    });
    Client::new(Tcp(addr))
}

fn run(client: &mut Client<Tcp>) -> Result<Vec<u8>, DownloadError> {
    let dir = TempDir::new().unwrap();
    let dest = dir.path().join("out");
    let result = download(client, "/file.bin", &dest, Options { chunk_len: 256 * 1024, max_retries: 3 });
    let left = fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(left, result.is_ok() as usize);
    result.map(|_| fs::read(dest).unwrap())
}

fn reply(id: u32, kind: Kind, payload: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, &Frame { id, kind, reply: true, payload }).unwrap();
    out
}

#[test]
fn downloads_a_file() {
    let mut client = console(|_| Act::Answer);
    assert_eq!(run(&mut client).unwrap(), sample());
    client.ping().unwrap();
}

#[test]
fn survives_drops_and_truncated_replies() {
    let mut client = console(|n| match n % 7 {
        3 => Act::Drop,
        5 => Act::Truncate(HEADER_LEN + 1),
        6 => Act::Truncate(5),
        _ => Act::Answer,
    });
    assert_eq!(run(&mut client).unwrap(), sample());
}

#[test]
fn a_silent_console_counts_as_disconnected() {
    // Request 0 is the greeting.
    let mut client = console(|n| if n == 0 { Act::Answer } else { Act::Silence });
    client.reconnect().unwrap();
    assert_eq!(client.ping(), Err(RemoteError::Disconnected));
    // The late reply must not be taken for the answer to a later request.
    assert_eq!(client.ping(), Err(RemoteError::Disconnected));
}

#[test]
fn a_missing_file_keeps_the_connection() {
    let mut client = console(|_| Act::Answer);
    client.reconnect().unwrap();
    assert_eq!(client.stat("/none"), Err(RemoteError::NotFound));
    client.ping().unwrap();
}

#[test]
fn rejects_malformed_replies_and_drops_the_connection() {
    let huge = [&u32::MAX.to_le_bytes()[..], &[0; 8]].concat();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("huge length", huge),
        ("wrong id", reply(99, Kind::Ping, ok(&[]))),
        ("wrong kind", reply(2, Kind::Stat, ok(&[]))),
        ("not a reply", {
            let mut b = reply(2, Kind::Ping, ok(&[]));
            b[9] = 0;
            b
        }),
        ("reserved byte", {
            let mut b = reply(2, Kind::Ping, ok(&[]));
            b[10] = 1;
            b
        }),
        ("unknown kind", {
            let mut b = reply(2, Kind::Ping, ok(&[]));
            b[8] = 200;
            b
        }),
        ("no status", reply(2, Kind::Ping, vec![0])),
        ("extra body", reply(2, Kind::Ping, ok(b"x"))),
    ];
    for (name, bytes) in cases {
        let mut client = console(move |n| if n == 0 { Act::Answer } else { Act::Raw(bytes.clone()) });
        client.reconnect().unwrap();
        assert!(matches!(client.ping(), Err(RemoteError::Failed(_))), "{name}");
        assert_eq!(client.ping(), Err(RemoteError::Disconnected), "{name}: connection kept");
    }
}

#[test]
fn rejects_more_data_than_requested() {
    let mut client =
        console(|n| if n == 0 { Act::Answer } else { Act::Raw(reply(2, Kind::Read, ok(&[0; 11]))) });
    client.reconnect().unwrap();
    assert!(matches!(client.read_at("/file.bin", 0, &mut [0; 10]), Err(RemoteError::Failed(_))));
}

#[test]
fn rejects_another_protocol_version() {
    let hello = ok(&[&MAGIC[..], &(VERSION + 1).to_le_bytes()].concat());
    let mut client = console(move |_| Act::Raw(reply(1, Kind::Hello, hello.clone())));
    assert!(matches!(client.reconnect(), Err(RemoteError::Failed(_))));
    assert_eq!(client.ping(), Err(RemoteError::Disconnected));
}

#[test]
fn error_text_from_the_console_is_bounded_and_printable() {
    let payload = [&9u16.to_le_bytes()[..], b"\x1b[31mbad\n", &[b'x'; 5000]].concat();
    let mut client =
        console(move |n| if n == 0 { Act::Answer } else { Act::Raw(reply(2, Kind::Ping, payload.clone())) });
    client.reconnect().unwrap();
    let Err(RemoteError::Failed(text)) = client.ping() else { panic!() };
    assert!(text.len() < 300 && !text.contains(['\x1b', '\n']), "{text:?}");
}

#[test]
fn random_bytes_never_break_the_frame_reader() {
    let mut x = 1u64;
    for _ in 0..200_000 {
        let bytes: Vec<u8> = (0..40)
            .map(|i| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let b = (x >> 33) as u8;
                // Keep most headers plausible so the payload path is reached.
                match i {
                    0 => b % 40,
                    1..4 | 10 | 11 if b < 250 => 0,
                    8 | 9 => b % 7,
                    _ => b,
                }
            })
            .collect();
        if let Ok(f) = read_frame(&mut Cursor::new(&bytes)) {
            assert!(f.payload.len() <= bytes.len() - HEADER_LEN && f.payload.len() <= MAX_PAYLOAD);
        }
    }
}
