use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nxbridge_core::tls::TlsConnector;
use nxbridge_core::{Client, Connect, Meta, Page, Remote, RemoteError, Volume};
use nxbridge_drive::MountError;

use crate::Settings;

/// Where consoles listen.
pub const PORT: u16 = 28771;

#[derive(Debug)]
pub enum ConnectError {
    /// This computer is not paired with any console.
    NothingPaired,
    /// No console answered, and none has been used before.
    NotFound,
    /// The console is off, asleep or elsewhere.
    Unreachable,
    /// What answered is not a console paired with this computer.
    Refused(String),
    Local(io::Error),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingPaired => f.write_str("no console is paired with this computer yet"),
            Self::NotFound => f.write_str("no console was found in this network"),
            Self::Unreachable => f.write_str("the console cannot be reached"),
            Self::Refused(why) => write!(f, "this console and this computer are not paired ({why})"),
            Self::Local(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ConnectError {}

impl From<io::Error> for ConnectError {
    fn from(e: io::Error) -> Self {
        Self::Local(e)
    }
}

/// Connects to whichever paired console is at `addr`.
pub fn find_console(
    settings: &Settings,
    addr: SocketAddr,
    timeout: Duration,
) -> Result<Client<TlsConnector>, ConnectError> {
    let identity = settings.identity()?;
    let mut result = Err(ConnectError::NothingPaired);
    for console in settings.consoles()? {
        let mut client = Client::new(TlsConnector::new(addr, console, &identity, timeout)?);
        match client.reconnect() {
            Ok(()) => return Ok(client),
            Err(RemoteError::Disconnected) => return Err(ConnectError::Unreachable),
            Err(e) => result = Err(ConnectError::Refused(e.to_string())),
        }
    }
    result
}

/// A connection used by both the drive and [`keep_connected`].
pub struct Shared<C: Connect>(Arc<Mutex<Client<C>>>);

impl<C: Connect> Clone for Shared<C> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<C: Connect> Shared<C> {
    fn lock(&self) -> MutexGuard<'_, Client<C>> {
        // A client drops its connection before anything that could panic.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the console answers, if need be on a new connection.
    fn is_alive(&self) -> bool {
        let mut client = self.lock();
        client.ping().is_ok() || client.reconnect().is_ok()
    }
}

impl<C: Connect> Remote for Shared<C> {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.lock().stat(path)
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.lock().read_at(path, version, offset, buf)
    }

    fn read_range(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.lock().read_range(path, version, offset, buf)
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        self.lock().volume()
    }

    fn list_page(&mut self, path: &str, first: u32) -> Result<Page, RemoteError> {
        self.lock().list_page(path, first)
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        self.lock().reconnect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The drive is at this place, such as `X:`.
    Connected(String),
    /// There is no drive, for this reason. It is tried again.
    Waiting(String),
}

pub struct Timing {
    /// Limit of each network operation. A console that is loading a game can be
    /// silent for more than ten seconds.
    pub timeout: Duration,
    /// Time between checks of a connection. The console gives up after a minute
    /// of silence.
    pub check: Duration,
    /// Time between attempts to connect.
    pub retry: Duration,
    /// How long the console may be out of reach before the drive is removed.
    pub grace: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            check: Duration::from_secs(15),
            retry: Duration::from_secs(5),
            grace: Duration::from_secs(20),
        }
    }
}

/// Shows a drive whenever the console can be reached, until `stop` receives
/// something or is closed.
///
/// `search` returns where consoles may be. The place where one was last found
/// is tried as well, since some networks do not let devices search.
///
/// `mount` creates the drive and says where it is. Dropping what it returns has
/// to remove the drive. `report` is called when the status changes.
pub fn keep_connected<D>(
    settings: &Settings,
    timing: &Timing,
    stop: &Receiver<()>,
    mut search: impl FnMut() -> Vec<SocketAddr>,
    mut mount: impl FnMut(Shared<TlsConnector>) -> Result<(D, String), MountError>,
    mut report: impl FnMut(&Status),
) {
    let mut last = None;
    let mut report = |status: Status| {
        if last.as_ref() != Some(&status) {
            report(&status);
            last = Some(status);
        }
    };
    let stops_within = |time| !matches!(stop.recv_timeout(time), Err(RecvTimeoutError::Timeout));
    let mut connect = || {
        // Read again each time, since pairing happens in another program.
        if settings.consoles()?.is_empty() {
            return Err(ConnectError::NothingPaired);
        }
        let known = settings.address()?;
        let mut places = search();
        if let Some(known) = known {
            // It goes first if it answered, and last if it did not.
            let answered = places.contains(&known);
            places.retain(|p| *p != known);
            places.insert(if answered { 0 } else { places.len() }, known);
        }
        let mut result = Err(ConnectError::NotFound);
        for place in places {
            result = find_console(settings, place, timing.timeout);
            if result.is_ok() {
                if known != Some(place) {
                    settings.set_address(place)?;
                }
                break;
            }
        }
        result
    };
    loop {
        match connect() {
            Err(e) => report(Status::Waiting(e.to_string())),
            Ok(client) => {
                let client = Shared(Arc::new(Mutex::new(client)));
                match mount(client.clone()) {
                    Err(e) => report(Status::Waiting(e.to_string())),
                    Ok((drive, place)) => {
                        report(Status::Connected(place));
                        let mut lost: Option<Instant> = None;
                        while lost.is_none_or(|since| since.elapsed() < timing.grace) {
                            if stops_within(if lost.is_some() { timing.retry } else { timing.check }) {
                                return;
                            }
                            let start = Instant::now();
                            lost = if client.is_alive() { None } else { lost.or(Some(start)) };
                        }
                        drop(drive);
                        report(Status::Waiting(ConnectError::Unreachable.to_string()));
                    }
                }
            }
        }
        if stops_within(timing.retry) {
            return;
        }
    }
}
