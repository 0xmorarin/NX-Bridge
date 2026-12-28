//! What was deleted or replaced on a console stays in its trash. More requests
//! to the program that is connected to it:
//!
//! - `trash <console>` is answered by a line for each item, and `end`.
//! - `restore <console> <id> <path>` and `purge <console> <id>` are answered by
//!   `done`.

use std::io::Write;

use nxbridge_core::tls::{Fingerprint, TlsConnector};
use nxbridge_core::{Connect, Options, RemoteError, Store, TrashItem, list_trash, once};

use crate::backups::{BackupClient, SaveProblem};
use crate::session::Shared;

const FOLDER: u8 = 1;
const PARTIAL: u8 = 2;
const REPLACED: u8 = 4;
const UNCLEAR: u8 = 8;

fn words(item: &TrashItem) -> String {
    let flags = [
        (item.is_dir, FOLDER),
        (item.is_partial, PARTIAL),
        (item.replaced, REPLACED),
        (item.is_unclear, UNCLEAR),
    ];
    let flags: u8 = flags.iter().filter(|(is_set, _)| *is_set).map(|(_, flag)| flag).sum();
    // A name with a line break cannot be on an SD card.
    let path = item.path.as_deref().filter(|p| !p.contains(char::is_control)).unwrap_or_default();
    format!("{:016x} {flags} {} {} {path}", item.id, item.len, item.removed)
}

fn item_of(line: &str) -> Option<TrashItem> {
    // The path can contain spaces.
    let mut words = line.splitn(5, ' ');
    let id = u64::from_str_radix(words.next()?, 16).ok()?;
    let flags: u8 = words.next()?.parse().ok()?;
    let (len, removed) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
    let path = Some(words.next()?).filter(|p| !p.is_empty()).map(Into::into);
    Some(TrashItem {
        id,
        path,
        replaced: flags & REPLACED != 0,
        is_dir: flags & FOLDER != 0,
        is_partial: flags & PARTIAL != 0,
        is_unclear: flags & UNCLEAR != 0,
        len,
        removed,
    })
}

fn list<C: Connect>(client: &mut Shared<C>) -> Result<Vec<TrashItem>, RemoteError> {
    list_trash(client, Options::default().max_retries)
}

fn restore<C: Connect>(client: &mut Shared<C>, id: u64, path: &str) -> Result<(), RemoteError> {
    once(client, Options::default().max_retries, |c, ticket| c.restore(ticket, id, path))
}

fn purge<C: Connect>(client: &mut Shared<C>, id: u64) -> Result<(), RemoteError> {
    once(client, Options::default().max_retries, |c, ticket| c.purge(ticket, id))
}

/// Returns `None` if the request is not about the trash.
pub(crate) fn carry_out<'a>(
    request: Option<&str>,
    words: &mut impl Iterator<Item = &'a str>,
    client: &mut Shared<TlsConnector>,
    out: &mut impl Write,
) -> Option<Result<(), SaveProblem>> {
    let mut id = || words.next().and_then(|w| u64::from_str_radix(w, 16).ok());
    let nonsense = || Some(Err(SaveProblem::Other("the request makes no sense".into())));
    let result = match request? {
        "trash" => list(client).map_err(SaveProblem::from).and_then(|items| {
            for item in &items {
                writeln!(out, "{}", self::words(item))?;
            }
            Ok(writeln!(out, "end")?)
        }),
        "restore" => {
            let Some(id) = id() else { return nonsense() };
            let path = words.collect::<Vec<_>>().join(" ");
            restore(client, id, &path).map_err(SaveProblem::from).and_then(|()| Ok(writeln!(out, "done")?))
        }
        "purge" => {
            let Some(id) = id() else { return nonsense() };
            purge(client, id).map_err(SaveProblem::from).and_then(|()| Ok(writeln!(out, "done")?))
        }
        _ => return None,
    };
    Some(result)
}

impl BackupClient {
    /// What is in the trash of a console.
    pub fn trash(&self, console: Fingerprint) -> Result<Vec<TrashItem>, SaveProblem> {
        let mut answer = self.ask(&format!("trash {console:?}"))?;
        let mut items = Vec::new();
        loop {
            let line = Self::next(&mut answer)?;
            if line == "end" {
                return Ok(items);
            }
            let item = item_of(&line);
            items.push(item.ok_or_else(|| SaveProblem::Other("the answer makes no sense".into()))?);
        }
    }

    /// Moves something out of the trash. Never replaces anything.
    pub fn restore(&self, console: Fingerprint, id: u64, path: &str) -> Result<(), SaveProblem> {
        Self::next(&mut self.ask(&format!("restore {console:?} {id:x} {path}"))?).map(drop)
    }

    /// Destroys something in the trash for good.
    pub fn purge(&self, console: Fingerprint, id: u64) -> Result<(), SaveProblem> {
        Self::next(&mut self.ask(&format!("purge {console:?} {id:x}"))?).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{self, Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use console_sim::Console;
    use nxbridge_core::{Client, Remote, Subject};

    use super::*;

    type Act<'a> = &'a dyn Fn(&mut Shared<Lossy>, u64) -> Result<(), RemoteError>;

    /// Loses the next answer, after the request has been carried out.
    struct Lossy(SocketAddr, Arc<AtomicBool>);
    struct LossyStream(TcpStream, Arc<AtomicBool>);

    impl Connect for Lossy {
        type Stream = LossyStream;
        fn connect(&mut self) -> io::Result<LossyStream> {
            let stream = TcpStream::connect(self.0)?;
            stream.set_read_timeout(Some(Duration::from_secs(30)))?;
            Ok(LossyStream(stream, self.1.clone()))
        }
    }

    impl Read for LossyStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = self.0.read(buf)?;
            if self.1.swap(false, Ordering::SeqCst) {
                Err(io::ErrorKind::ConnectionReset.into())
            } else {
                Ok(len)
            }
        }
    }

    impl Write for LossyStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    #[test]
    fn an_answer_that_was_lost_is_asked_for_again() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let console = Console::start(dir.path(), 1).unwrap();
        let loses = Arc::new(AtomicBool::new(false));
        let mut client = Client::new(Lossy(console.addr, loses.clone()));
        client.reconnect().unwrap();
        let mut shared = Shared(Arc::new(Mutex::new(client)));
        let ids = ["/a", "/b"].map(|path| {
            let what = Subject::File(shared.stat(path).unwrap().version);
            once(&mut shared, 1, |c, ticket| c.trash(ticket, path, what)).unwrap()
        });

        // The answer to the request itself is lost, not the one with the ticket.
        let mut lose = |act: Act| {
            let mut is_first = true;
            let result = once(&mut shared, 1, |c, ticket| {
                loses.store(std::mem::take(&mut is_first), Ordering::SeqCst);
                act(c, ticket)
            });
            assert!(!is_first && !loses.load(Ordering::SeqCst));
            result
        };
        lose(&|c, ticket| c.restore(ticket, ids[0], "/a")).unwrap();
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"a");
        lose(&|c, ticket| c.purge(ticket, ids[1])).unwrap();
        // It really is gone, and that is no success.
        assert_eq!(lose(&|c, ticket| c.purge(ticket, ids[1])), Err(RemoteError::NotFound));
        assert_eq!(restore(&mut shared, ids[0], "/x"), Err(RemoteError::NotFound));
        assert_eq!(purge(&mut shared, ids[0]), Err(RemoteError::NotFound));
        assert_eq!(list(&mut shared), Ok(Vec::new()));
    }

    #[test]
    fn trash_items_are_read_as_they_were_written() {
        for flags in 0..16 {
            for path in [None, Some("/a  b/ゲーム 1.txt ".to_string())] {
                let item = TrashItem {
                    id: u64::MAX - 1,
                    path,
                    replaced: flags & 4 != 0,
                    is_dir: flags & 1 != 0,
                    is_partial: flags & 2 != 0,
                    is_unclear: flags & 8 != 0,
                    len: 5,
                    removed: 9,
                };
                assert_eq!(item_of(&words(&item)), Some(item));
            }
        }
        assert_eq!(item_of("end"), None);
        assert_eq!(item_of("1 0 2 3"), None);
    }
}
