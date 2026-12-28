//! Transfer logic for NX Bridge, independent of the connection used.

mod download;
mod remote;

pub use download::{DownloadError, Options, Report, download};
pub use remote::{Digest, Meta, Remote, RemoteError};
