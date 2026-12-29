//! Keeps backups of save data on this computer.
//!
//! A backup is a folder with the files of one save and a [`Manifest`]. It
//! appears only when complete and checked, and is never changed afterwards.
#![cfg(windows)]

mod console;
mod create;
mod manifest;
mod names;
#[cfg(feature = "restoring")]
mod restore;
mod store;
mod system;
#[cfg(feature = "restoring")]
mod target;

pub use console::ConsoleSave;
pub use create::{BackupError, Options, SaveSource};
pub use manifest::{File, Folder, Manifest, Save, environment_of, environment_words, kind_of, kind_word};
pub use nxbridge_core::{Environment, SaveKind as Kind};
#[cfg(feature = "restoring")]
pub use restore::{Opened, RestoreError, Restored, Room, SaveTarget};
pub use store::{Backup, Damage, Folders, check};
pub use system::local_time;
#[cfg(feature = "restoring")]
pub use target::ConsoleTarget;
