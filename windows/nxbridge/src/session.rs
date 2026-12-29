use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant};

use nxbridge_core::tls::{Fingerprint, Identity, TlsConnector};
#[cfg(feature = "restoring")]
use nxbridge_core::{ChangeSaves, SaveChange, SaveRoom};
use nxbridge_core::{
    Client, Connect, Entry, Meta, Page, Remote, RemoteError, SaveId, SaveInfo, Saves, System, Volume,
};
#[cfg(feature = "writing")]
use nxbridge_core::{Committed, Digest, Move, Store, Subject, TrashPage};
use nxbridge_drive::{Drive, MountError, MountOptions};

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

fn connect_to(
    identity: &Identity,
    console: Fingerprint,
    addr: SocketAddr,
    timeout: Duration,
) -> Result<Client<TlsConnector>, ConnectError> {
    let mut client = Client::new(TlsConnector::new(addr, console, identity, timeout)?);
    match client.reconnect() {
        Ok(()) => Ok(client),
        Err(RemoteError::Disconnected) => Err(ConnectError::Unreachable),
        Err(e) => Err(ConnectError::Refused(e.to_string())),
    }
}

/// Connects to whichever paired console is at `addr`.
pub fn find_console(
    settings: &Settings,
    addr: SocketAddr,
    timeout: Duration,
) -> Result<(Fingerprint, Client<TlsConnector>), ConnectError> {
    let identity = settings.identity()?;
    let mut result = Err(ConnectError::NothingPaired);
    for console in settings.consoles()? {
        result = connect_to(&identity, console, addr, timeout).map(|client| (console, client));
        if !matches!(result, Err(ConnectError::Refused(_))) {
            break;
        }
    }
    result
}

/// A connection used by the drive, for backups and by [`keep_connected`].
pub struct Shared<C: Connect> {
    client: Arc<Mutex<Client<C>>>,
    counters: Arc<Counters>,
}

/// Content of files that has been transferred since the connection was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    pub received: u64,
    pub sent: u64,
}

/// Apart from the client, which is locked while it waits for the console.
#[derive(Default)]
struct Counters {
    received: AtomicU64,
    sent: AtomicU64,
}

impl<C: Connect> Clone for Shared<C> {
    fn clone(&self) -> Self {
        Self { client: self.client.clone(), counters: self.counters.clone() }
    }
}

impl<C: Connect> Shared<C> {
    pub(crate) fn new(client: Client<C>) -> Self {
        Self { client: Arc::new(Mutex::new(client)), counters: Arc::default() }
    }

    /// Does not wait for what the connection is used for.
    pub(crate) fn traffic(&self) -> Traffic {
        let get = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        Traffic { received: get(&self.counters.received), sent: get(&self.counters.sent) }
    }

    fn received(&self, result: Result<usize, RemoteError>) -> Result<usize, RemoteError> {
        let count = *result.as_ref().unwrap_or(&0);
        self.counters.received.fetch_add(count as u64, Ordering::Relaxed);
        result
    }

    fn lock(&self) -> MutexGuard<'_, Client<C>> {
        // A client drops its connection before anything that could panic.
        self.client.lock().unwrap_or_else(PoisonError::into_inner)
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
        let result = self.lock().read_at(path, version, offset, buf);
        self.received(result)
    }

    fn read_range(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        let result = self.lock().read_range(path, version, offset, buf);
        self.received(result)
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

impl<C: Connect> Saves for Shared<C> {
    fn system(&mut self) -> Result<System, RemoteError> {
        self.lock().system()
    }

    fn saves(&mut self) -> Result<Vec<SaveInfo>, RemoteError> {
        self.lock().saves()
    }

    fn open_save(&mut self, save: &SaveId) -> Result<u64, RemoteError> {
        self.lock().open_save(save)
    }

    fn save_folder(&mut self, path: &str, revision: u64) -> Result<Vec<Entry>, RemoteError> {
        self.lock().save_folder(path, revision)
    }

    fn read_save(
        &mut self,
        path: &str,
        revision: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        let result = self.lock().read_save(path, revision, offset, buf);
        self.received(result)
    }

    fn close_save(&mut self) -> Result<(), RemoteError> {
        self.lock().close_save()
    }
}

/// If something else makes a new connection meanwhile, the changes are lost, and
/// the next one fails.
#[cfg(feature = "restoring")]
impl<C: Connect> ChangeSaves for Shared<C> {
    fn begin_changes(&mut self, save: &SaveId, revision: u64) -> Result<SaveRoom, RemoteError> {
        self.lock().begin_changes(save, revision)
    }

    fn change_save(&mut self, change: SaveChange) -> Result<(), RemoteError> {
        self.lock().change_save(change)?;
        if let SaveChange::Write(_, _, data) = change {
            self.counters.sent.fetch_add(data.len() as u64, Ordering::Relaxed);
        }
        Ok(())
    }
}

#[cfg(feature = "writing")]
impl<C: Connect> Store for Shared<C> {
    fn ticket(&mut self) -> Result<u64, RemoteError> {
        self.lock().ticket()
    }

    fn begin(&mut self, path: &str, len: u64, modified: u64) -> Result<u64, RemoteError> {
        self.lock().begin(path, len, modified)
    }

    fn begin_replacing(
        &mut self,
        path: &str,
        version: u64,
        len: u64,
        modified: u64,
    ) -> Result<u64, RemoteError> {
        self.lock().begin_replacing(path, version, len, modified)
    }

    fn stored(&mut self, id: u64) -> Result<u64, RemoteError> {
        self.lock().stored(id)
    }

    fn append(&mut self, id: u64, offset: u64, data: &[u8]) -> Result<(), RemoteError> {
        self.lock().append(id, offset, data)?;
        self.counters.sent.fetch_add(data.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn check(&mut self, id: u64, offset: u64, len: u32) -> Result<Digest, RemoteError> {
        self.lock().check(id, offset, len)
    }

    fn digest(&mut self, path: &str, version: u64, offset: u64, len: u32) -> Result<Digest, RemoteError> {
        self.lock().digest(path, version, offset, len)
    }

    fn commit(&mut self, id: u64) -> Result<Committed, RemoteError> {
        self.lock().commit(id)
    }

    fn abort(&mut self, id: u64) -> Result<(), RemoteError> {
        self.lock().abort(id)
    }

    fn create_dir(&mut self, ticket: u64, path: &str) -> Result<(), RemoteError> {
        self.lock().create_dir(ticket, path)
    }

    fn rename(
        &mut self,
        ticket: u64,
        from: &str,
        what: Subject,
        to: &str,
        how: Move,
    ) -> Result<Option<u64>, RemoteError> {
        self.lock().rename(ticket, from, what, to, how)
    }

    fn trash(&mut self, ticket: u64, path: &str, what: Subject) -> Result<u64, RemoteError> {
        self.lock().trash(ticket, path, what)
    }

    fn trash_page(&mut self, first: u32) -> Result<TrashPage, RemoteError> {
        self.lock().trash_page(first)
    }

    fn restore(&mut self, ticket: u64, id: u64, path: &str) -> Result<(), RemoteError> {
        self.lock().restore(ticket, id, path)
    }

    fn purge(&mut self, ticket: u64, id: u64) -> Result<(), RemoteError> {
        self.lock().purge(ticket, id)
    }
}

/// Why there is no drive. Each program says it in the user's language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Nothing is known yet.
    Starting,
    NothingPaired,
    NotFound,
    Unreachable,
    Refused,
    NoWinFsp,
    NoLetter,
    Other(String),
}

impl From<ConnectError> for Problem {
    fn from(e: ConnectError) -> Self {
        match e {
            ConnectError::NothingPaired => Self::NothingPaired,
            ConnectError::NotFound => Self::NotFound,
            ConnectError::Unreachable => Self::Unreachable,
            ConnectError::Refused(_) => Self::Refused,
            ConnectError::Local(e) => Self::Other(e.to_string()),
        }
    }
}

impl From<MountError> for Problem {
    fn from(e: MountError) -> Self {
        match e {
            MountError::NotInstalled => Self::NoWinFsp,
            MountError::LetterUnavailable => Self::NoLetter,
            e => Self::Other(e.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The drive is at this place, such as `X:`.
    Connected(String),
    /// There is no drive, for this reason. It is tried again.
    Waiting(Problem),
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

/// What [`keep_connected`] is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overview {
    /// Why there are no consoles to connect to.
    pub problem: Option<Problem>,
    /// All paired consoles, always in the same order.
    pub consoles: Vec<(Fingerprint, Status)>,
}

/// Addresses that are in use for one of the consoles. Others need not be looked
/// for there, and would only have to wait.
#[derive(Default)]
struct Claims(Mutex<HashSet<SocketAddr>>);

struct Claim<'a>(&'a Claims, SocketAddr);

impl Claims {
    fn set(&self) -> MutexGuard<'_, HashSet<SocketAddr>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self, addr: SocketAddr) -> Option<Claim<'_>> {
        let is_new = self.set().insert(addr);
        // Made only then, as dropping one frees the address.
        is_new.then(|| Claim(self, addr))
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.set().remove(&self.1);
    }
}

/// Shows a drive for each paired console whenever it can be reached, until
/// `stop` receives something or is closed.
///
/// `search` returns where consoles may be. The place where one was last found
/// is tried as well, since some networks do not let devices search.
///
/// `mount` creates the drive and says where it is. Dropping what it returns has
/// to remove the drive. `report` is called when something changes.
pub fn keep_connected<D>(
    settings: &Settings,
    timing: &Timing,
    stop: &Receiver<()>,
    search: impl Fn() -> Vec<SocketAddr> + Sync,
    mount: impl Fn(Fingerprint, Shared<TlsConnector>) -> Result<(D, String), MountError> + Sync,
    report: impl Fn(&Overview) + Sync,
) {
    let claims = Claims::default();
    let overview = Mutex::new((Overview::default(), false));
    let change = |edit: &dyn Fn(&mut Overview)| {
        let mut guard = overview.lock().unwrap_or_else(PoisonError::into_inner);
        let (current, reported) = &mut *guard;
        let before = current.clone();
        edit(current);
        if !*reported || *current != before {
            *reported = true;
            // While locked, so that the reports are in order.
            report(current);
        }
    };
    let keep = Keep { settings, timing, claims: &claims, search: &search, mount: &mount };
    thread::scope(|scope| {
        // Dropping the sender ends the thread.
        let mut running: HashMap<Fingerprint, (Sender<()>, ScopedJoinHandle<'_, ()>)> = HashMap::new();
        loop {
            // Read again each time, since pairing happens in another program.
            let (mut consoles, problem) = match settings.consoles() {
                Ok(consoles) if consoles.is_empty() => (consoles, Some(Problem::NothingPaired)),
                Ok(consoles) => (consoles, None),
                Err(e) => (Vec::new(), Some(Problem::Other(e.to_string()))),
            };
            consoles.sort_by_key(|c| c.0);
            running.retain(|console, (_, thread)| consoles.contains(console) && !thread.is_finished());
            change(&|overview| {
                overview.problem.clone_from(&problem);
                let status = |c: &Fingerprint| {
                    let known = overview.consoles.iter().find(|(console, _)| console == c);
                    known.map_or(Status::Waiting(Problem::Starting), |(_, status)| status.clone())
                };
                overview.consoles = consoles.iter().map(|c| (*c, status(c))).collect();
            });
            for console in consoles {
                running.entry(console).or_insert_with(|| {
                    let (sender, stop) = channel();
                    let (keep, change) = (&keep, &change);
                    let thread = scope.spawn(move || {
                        keep.connected(console, &stop, |status| {
                            change(&|overview| {
                                for (_, s) in overview.consoles.iter_mut().filter(|(c, _)| *c == console) {
                                    s.clone_from(&status);
                                }
                            });
                        });
                    });
                    (sender, thread)
                });
            }
            if stops_within(stop, timing.retry) {
                return;
            }
        }
    });
}

/// What a console is called until the user gives it a name.
pub fn default_name(console: Fingerprint) -> String {
    // The same as the start of the name in the folder with the settings.
    format!("NX Bridge {:.4}", format!("{console:?}"))
}

/// Shows a console as a drive. Unless `letter` is given, it gets the one it had
/// last time if possible.
pub fn mount_console(
    settings: &Settings,
    console: Fingerprint,
    client: impl Remote + Send + 'static,
    letter: Option<char>,
) -> Result<(Drive, String), MountError> {
    mount_with(settings, console, letter, |options| Drive::mount(client, options))
}

/// Like [`mount_console`], but programs can also change files. What cannot be
/// stored goes to `unsaved`, and `told` is called then. If the console does not
/// let anyone change its SD card, the drive is read-only, so that Windows says so
/// at once.
#[cfg(feature = "writing")]
pub fn mount_writable(
    settings: &Settings,
    console: Fingerprint,
    mut client: impl Store + Send + 'static,
    letter: Option<char>,
    unsaved: &crate::UnsavedFiles,
    told: impl Fn(&crate::Unsaved) + Send + Sync + 'static,
) -> Result<(Drive, String), MountError> {
    // Without a ticket nothing can change. After any other error it may work later.
    if let Err(RemoteError::Failed(_)) = client.ticket() {
        return mount_console(settings, console, client, letter);
    }
    let writing = unsaved.of_drive(console, told).map_err(MountError::Local)?;
    mount_with(settings, console, letter, |options| Drive::mount_writable(client, options, writing))
}

fn mount_with(
    settings: &Settings,
    console: Fingerprint,
    letter: Option<char>,
    mount: impl FnOnce(MountOptions) -> Result<Drive, MountError>,
) -> Result<(Drive, String), MountError> {
    // Neither is worth failing for.
    let preferred = settings.letter(console).unwrap_or_default();
    let several = settings.consoles().is_ok_and(|c| c.len() > 1);
    let mut options = MountOptions { letter, preferred, ..MountOptions::default() };
    if let Ok(Some(name)) = settings.name(console) {
        options.label = name;
    } else if several {
        options.label = default_name(console);
    }
    let drive = mount(options)?;
    let place = drive.mount_point();
    if let Some(letter) = place.chars().next().filter(|c| preferred != Some(*c)) {
        let _ = settings.set_letter(console, letter);
    }
    Ok((drive, place))
}

fn stops_within(stop: &Receiver<()>, time: Duration) -> bool {
    !matches!(stop.recv_timeout(time), Err(RecvTimeoutError::Timeout))
}

struct Keep<'a, S, M> {
    settings: &'a Settings,
    timing: &'a Timing,
    claims: &'a Claims,
    search: &'a S,
    mount: &'a M,
}

impl<S, M, D> Keep<'_, S, M>
where
    S: Fn() -> Vec<SocketAddr>,
    M: Fn(Fingerprint, Shared<TlsConnector>) -> Result<(D, String), MountError>,
{
    /// Looks for one console. `others` holds the places of other devices, and
    /// when they turned out to be that.
    fn connect(
        &self,
        console: Fingerprint,
        others: &mut HashMap<SocketAddr, Instant>,
    ) -> Result<(Client<TlsConnector>, Claim<'_>), ConnectError> {
        let identity = self.settings.identity()?;
        let known = self.settings.address(console)?;
        let mut places = (self.search)();
        if let Some(known) = known {
            // It goes first if it answered, and last if it did not.
            let answered = places.contains(&known);
            places.retain(|p| *p != known);
            places.insert(if answered { 0 } else { places.len() }, known);
        }
        others.retain(|_, since| since.elapsed() < self.timing.retry * 12);
        let mut result = Err(ConnectError::NotFound);
        for place in places {
            if others.contains_key(&place) {
                continue;
            }
            let Some(claim) = self.claims.take(place) else { continue };
            match connect_to(&identity, console, place, self.timing.timeout) {
                Ok(client) => {
                    if known != Some(place) {
                        self.settings.set_address(console, place)?;
                    }
                    return Ok((client, claim));
                }
                Err(e) => {
                    if matches!(e, ConnectError::Refused(_)) {
                        others.insert(place, Instant::now());
                    }
                    result = Err(e);
                }
            }
        }
        result
    }

    fn connected(&self, console: Fingerprint, stop: &Receiver<()>, report: impl Fn(Status)) {
        let mut others = HashMap::new();
        loop {
            match self.connect(console, &mut others) {
                Err(e) => report(Status::Waiting(e.into())),
                Ok((client, _claim)) => {
                    let client = Shared::new(client);
                    match (self.mount)(console, client.clone()) {
                        Err(e) => report(Status::Waiting(e.into())),
                        Ok((drive, place)) => {
                            report(Status::Connected(place));
                            let mut lost: Option<Instant> = None;
                            while lost.is_none_or(|since| since.elapsed() < self.timing.grace) {
                                let pause =
                                    if lost.is_some() { self.timing.retry } else { self.timing.check };
                                if stops_within(stop, pause) {
                                    return;
                                }
                                let start = Instant::now();
                                lost = if client.is_alive() { None } else { lost.or(Some(start)) };
                            }
                            drop(drive);
                            report(Status::Waiting(Problem::Unreachable));
                        }
                    }
                }
            }
            if stops_within(stop, self.timing.retry) {
                return;
            }
        }
    }
}
