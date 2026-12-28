//! Pairs this computer with consoles and keeps it connected to them.
#![cfg(windows)]

mod discovery;
mod files;
mod instance;
mod pairing;
mod protect;
mod session;
mod settings;

pub use discovery::{ask, search};
pub use instance::Instance;
pub use pairing::{PairError, pair};
pub use session::{ConnectError, PORT, Shared, Status, Timing, find_console, keep_connected};
pub use settings::Settings;
