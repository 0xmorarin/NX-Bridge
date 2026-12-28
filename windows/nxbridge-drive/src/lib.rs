//! Shows a console's files as a Windows drive, using WinFsp. It is read-only
//! except for tests of the feature `writing`.
#![cfg(windows)]

mod mount;
mod security;
mod tree;
mod winfsp;
#[cfg(feature = "writing")]
mod writing;

pub use mount::{Drive, MountError, MountOptions};
#[cfg(feature = "writing")]
pub use writing::{Content, Failure, Task, Why, Writing};
