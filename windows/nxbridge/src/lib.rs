//! Pairs this computer with consoles and keeps it connected to them.
#![cfg(windows)]

mod autostart;
mod cards;
mod discovery;
mod files;
mod instance;
mod language;
mod pairing;
mod protect;
mod session;
mod settings;
mod status_file;

pub use autostart::Autostart;
pub use cards::cards;
pub use discovery::{ask, search};
pub use instance::{Instance, is_running};
pub use language::{LANGUAGES, Texts};
pub use pairing::{PairError, pair, remove_others, reset, unpair};
pub use session::{
    ConnectError, Overview, PORT, Problem, Shared, Status, Timing, default_name, find_console,
    keep_connected, mount_console,
};
pub use settings::Settings;
