//! Transfer logic and protocol for NX Bridge.

mod client;
mod download;
pub mod frame;
mod list;
mod once;
mod remote;
mod saves;
pub mod tls;
mod upload;

pub use client::{Client, Connect};
pub use download::{DownloadError, Options, Report, download, retrying};
pub use list::{MAX_ENTRIES, list};
pub use once::{list_trash, once};
pub use remote::{
    Committed, Digest, Entry, Meta, Move, Page, Remote, RemoteError, Store, Subject, TrashItem, TrashPage,
    Volume,
};
pub use saves::{
    ChangeSaves, Environment, MAX_CHANGE, MAX_SAVES, SaveChange, SaveId, SaveInfo, SaveKind, SaveRoom, Saves,
    System,
};
pub use upload::{Known, Sending, UploadError, move_over, replace, upload};
