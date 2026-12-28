//! Keeps backups of save data on this computer.
//!
//! A backup is a folder with the files of one save and a [`Manifest`]. It
//! appears only when complete and checked, and is never changed afterwards.
#![cfg(windows)]

mod create;
mod manifest;
mod names;
mod store;
mod system;

pub use create::{BackupError, Options, SaveSource};
pub use manifest::{Environment, File, Folder, Kind, Manifest, Save};
pub use store::{Backup, Damage, Folders, check};
pub use system::local_time;
