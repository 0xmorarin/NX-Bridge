//! Shows a console's files as a read-only Windows drive, using WinFsp.
#![cfg(windows)]

mod mount;
mod security;
mod tree;
mod winfsp;

pub use mount::{Drive, MountError, MountOptions};
