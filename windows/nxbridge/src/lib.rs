//! Pairs this computer with consoles and keeps it connected to them.
#![cfg(windows)]

mod autostart;
mod discovery;
mod files;
mod instance;
mod pairing;
mod protect;
mod session;
mod settings;

pub use autostart::Autostart;
pub use discovery::{ask, search};
pub use instance::Instance;
pub use pairing::{PairError, pair, remove_others, reset, unpair};
pub use session::{
    ConnectError, Overview, PORT, Shared, Status, Timing, find_console, keep_connected, mount_console,
};
pub use settings::Settings;
