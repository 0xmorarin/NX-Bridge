//! Pairs this computer with consoles and keeps it connected to them.
#![cfg(windows)]

mod activity;
mod automatic;
mod autostart;
mod backups;
mod cards;
mod discovery;
mod files;
mod instance;
mod language;
mod pairing;
mod pipe;
mod protect;
mod session;
mod settings;
mod status_file;
#[cfg(feature = "writing")]
mod trash;
#[cfg(feature = "writing")]
mod unsaved;

pub use activity::{Activity, Event, REMEMBERED, changes};
pub use automatic::{KEPT, Pace};
pub use autostart::Autostart;
pub use backups::{BackupClient, BackupService, Offer, SaveProblem};
pub use cards::cards;
pub use discovery::{ask, search};
pub use instance::{Instance, is_running};
pub use language::{LANGUAGES, Texts};
#[cfg(feature = "writing")]
pub use nxbridge_drive::{Content, Task, Why};
pub use pairing::{PairError, pair, remove_others, reset, unpair};
#[cfg(feature = "writing")]
pub use session::mount_writable;
pub use session::{
    ConnectError, Overview, PORT, Problem, Shared, Status, Timing, Traffic, default_name, find_console,
    keep_connected, mount_console,
};
pub use settings::Settings;
#[cfg(feature = "writing")]
pub use unsaved::{Reason, Unsaved, UnsavedFiles, describe_unsaved};
