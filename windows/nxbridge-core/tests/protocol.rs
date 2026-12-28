//! Runs the client against a stand-in console over real TCP connections.

use std::fs;
use std::io::{self, Cursor, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use nxbridge_core::frame::{
    Frame, HEADER_LEN, Kind, MAGIC, MAX_PAYLOAD, MAX_READ, VERSION, read_frame, write_frame,
};
use nxbridge_core::{
    Client, Connect, DownloadError, Entry, MAX_ENTRIES, Meta, Options, Remote, RemoteError, Volume, download,
    list,
};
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

fn checked(data: &[u8]) -> Vec<u8> {
    ok(&[&Sha256::digest(data)[..], data].concat())
}

fn entries(n: usize) -> Vec<Entry> {
    (0..n)
        .map(|i| Entry {
            name: format!("項目 {i}"),
            is_dir: i % 3 == 0,
            meta: Meta { len: i as u64 * 1000, version: 5, modified: 1_700_000_000 },
        })
        .collect()
}

fn encode(e: &Entry) -> Vec<u8> {
    let mut out = vec![e.is_dir as u8];
    out.extend(e.meta.len.to_le_bytes());
    out.extend(e.meta.version.to_le_bytes());
    out.extend(e.meta.modified.to_le_bytes());
    out.extend((e.name.len() as u16).to_le_bytes());
    out.extend(e.name.as_bytes());
    out
}

fn page(total: u32, entries: &[Entry]) -> Vec<u8> {
    ok(&[total.to_le_bytes().to_vec(), entries.iter().flat_map(encode).collect()].concat())
}

/// Number of entries the stand-in console puts in one page.
const PAGE: usize = 100;

fn answer(req: &Frame, data: &[u8]) -> Vec<u8> {
    let exists = |path: &[u8]| path == b"/file.bin";
    let missing = 1u16.to_le_bytes().to_vec();
    match req.kind {
        Kind::Hello => ok(&[&MAGIC[..], &VERSION.to_le_bytes()].concat()),
        Kind::Ping => ok(&[]),
        Kind::Stat if exists(&req.payload) => {
            ok(&[data.len() as u64, 7, 1_700_000_000].map(u64::to_le_bytes).concat())
        }
        Kind::List if &req.payload[4..] == b"/dir" => {
            let first = u32::from_le_bytes(req.payload[..4].try_into().unwrap()) as usize;
            let all = entries(1050);
            page(all.len() as u32, &all[first..(first + PAGE).min(all.len())])
        }
        Kind::Volume => ok(&[64 << 30, 5 << 30].map(u64::to_le_bytes).concat()),
        Kind::Read if exists(&req.payload[20..]) && req.payload[..8] != 7u64.to_le_bytes() => {
            2u16.to_le_bytes().to_vec()
        }
        Kind::Read if exists(&req.payload[20..]) => {
            let offset = u64::from_le_bytes(req.payload[8..16].try_into().unwrap()) as usize;
            let want = u32::from_le_bytes(req.payload[16..20].try_into().unwrap()) as usize;
            checked(&data[offset.min(data.len())..(offset + want).min(data.len())])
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
        console(|n| if n == 0 { Act::Answer } else { Act::Raw(reply(2, Kind::Read, checked(&[0; 11]))) });
    client.reconnect().unwrap();
    assert!(matches!(client.read_at("/file.bin", 7, 0, &mut [0; 10]), Err(RemoteError::Failed(_))));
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

#[test]
fn a_full_size_read_fits_in_one_reply() {
    let mut client = console(|_| Act::Answer);
    client.reconnect().unwrap();
    let mut buf = vec![0; MAX_READ + 1];
    assert_eq!(client.read_at("/file.bin", 7, 0, &mut buf), Ok(MAX_READ));
    assert_eq!(buf[..MAX_READ], sample()[..MAX_READ]);
}

#[test]
fn damaged_data_is_noticed_and_read_again() {
    // Request 2 is the first read.
    let mut damaged = checked(b"data");
    *damaged.last_mut().unwrap() ^= 1;
    let bad = reply(3, Kind::Read, damaged);
    let mut client = console(move |n| if n == 2 { Act::Raw(bad.clone()) } else { Act::Answer });
    client.reconnect().unwrap();
    client.ping().unwrap();
    assert_eq!(client.read_at("/file.bin", 7, 0, &mut [0; 4]), Err(RemoteError::Corrupt));
    let mut buf = [0; 4];
    assert_eq!(client.read_at("/file.bin", 7, 0, &mut buf), Ok(4));
    assert_eq!(buf, sample()[..4]);
}

#[test]
fn lists_a_folder_across_pages_and_disconnects() {
    let mut client = console(|n| match n % 7 {
        3 => Act::Drop,
        5 => Act::Truncate(HEADER_LEN + 9),
        _ => Act::Answer,
    });
    assert_eq!(list(&mut client, "/dir", 3).unwrap(), entries(1050));
    assert_eq!(list(&mut client, "/none", 3), Err(RemoteError::NotFound));
}

/// Lists a folder from a console that sends `pages` and then keeps answering
/// normally.
fn list_pages(pages: Vec<Vec<u8>>) -> Result<Vec<Entry>, RemoteError> {
    let mut client = console(move |n| match n.checked_sub(1).and_then(|i| pages.get(i)) {
        Some(p) => Act::Raw(reply(n as u32 + 1, Kind::List, p.clone())),
        None => Act::Answer,
    });
    client.reconnect().unwrap();
    list(&mut client, "/dir", 3)
}

#[test]
fn starts_over_when_the_folder_changes() {
    let some = entries(3);
    assert_eq!(list_pages(vec![page(3, &some[..1]), page(4, &some[1..2])]), Ok(entries(1050)));
    let repeated = [some[0].clone(), some[0].clone()];
    assert_eq!(list_pages(vec![page(2, &repeated)]), Ok(entries(1050)));
    let restless = (0..8).map(|i| page(3 + i % 2, &some[..1])).collect();
    assert!(matches!(list_pages(restless), Err(RemoteError::Failed(_))));
}

#[test]
fn rejects_malformed_listings() {
    let named = |name: &str| page(1, &[Entry { name: name.into(), ..entries(1).remove(0) }]);
    let mut bad_flags = page(1, &entries(1));
    bad_flags[6] = 2;
    let mut bad_utf8 = page(1, &entries(1));
    *bad_utf8.last_mut().unwrap() = 0xff;
    let mut short = page(1, &entries(1));
    short.pop();
    let mut cases = vec![
        ("no entries", page(1, &[])),
        ("too many entries", page(1, &entries(2))),
        ("huge folder", page(MAX_ENTRIES + 1, &entries(1))),
        ("flags", bad_flags),
        ("text", bad_utf8),
        ("cut short", short),
        ("long name", named(&"x".repeat(256))),
    ];
    for name in ["", ".", "..", "a/b", "a\\b", "..\\x", "C:", "file:stream", "nul\0"] {
        cases.push((name, named(name)));
    }
    for (name, bytes) in cases {
        assert!(matches!(list_pages(vec![bytes]), Err(RemoteError::Failed(_))), "{name:?}");
    }
    assert_eq!(list_pages(vec![named(&"あ".repeat(255))]).unwrap().len(), 1);
    assert_eq!(list_pages(vec![page(0, &[])]).unwrap(), []);
}

#[test]
fn reports_the_storage_size() {
    let mut client = console(|_| Act::Answer);
    client.reconnect().unwrap();
    assert_eq!(client.volume(), Ok(Volume { total: 64 << 30, free: 5 << 30 }));
}

#[test]
fn refuses_to_read_another_version() {
    let mut client = console(|_| Act::Answer);
    client.reconnect().unwrap();
    let meta = client.stat("/file.bin").unwrap();
    assert_eq!(meta, Meta { len: 300_000, version: 7, modified: 1_700_000_000 });
    assert_eq!(client.read_at("/file.bin", 6, 0, &mut [0; 4]), Err(RemoteError::Changed));
    assert_eq!(client.read_at("/file.bin", 7, 0, &mut [0; 4]), Ok(4));
}
