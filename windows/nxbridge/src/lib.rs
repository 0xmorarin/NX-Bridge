//! What this computer remembers, and how it is paired with a console.
#![cfg(windows)]

mod files;
mod pairing;
mod protect;
mod settings;

pub use pairing::{PairError, pair};
pub use settings::Settings;
