use std::fs;
use std::path::Path;
use std::time::SystemTime;

use nxbridge_core::{DownloadError, Meta, Options, Page, Remote, RemoteError, Volume, download};
use tempfile::TempDir;

const PATH: &str = "/file.bin";
const MODIFIED: u64 = 1_700_000_000;

/// An in-memory console holding one file, with faults on demand.
struct Mock {
    data: Vec<u8>,
    version: u64,
    connected: bool,
    calls: usize,
    /// Drop the connection on every n-th call.
    drop_every: Option<usize>,
    can_reconnect: bool,
    /// Report this many reads as damaged.
    damaged_reads: usize,
    /// Modify the file once reading reaches this offset.
    modify_at: Option<u64>,
    /// Reads made after the file was modified.
    late_reads: usize,
    max_read: usize,
    read_offsets: Vec<u64>,
}

impl Mock {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            version: 1,
            connected: true,
            calls: 0,
            drop_every: None,
            can_reconnect: true,
            damaged_reads: 0,
            modify_at: None,
            late_reads: 0,
            max_read: usize::MAX,
            read_offsets: Vec::new(),
        }
    }

    fn call(&mut self, path: &str) -> Result<(), RemoteError> {
        self.calls += 1;
        if self.drop_every.is_some_and(|n| self.calls.is_multiple_of(n)) {
            self.connected = false;
        }
        match (self.connected, path == PATH) {
            (false, _) => Err(RemoteError::Disconnected),
            (true, false) => Err(RemoteError::NotFound),
            (true, true) => Ok(()),
        }
    }
}

impl Remote for Mock {
    fn stat(&mut self, path: &str) -> Result<Meta, RemoteError> {
        self.call(path)?;
        Ok(Meta { len: self.data.len() as u64, version: self.version, modified: MODIFIED })
    }

    fn volume(&mut self) -> Result<Volume, RemoteError> {
        unimplemented!()
    }

    fn read_at(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        self.call(path)?;
        if version != self.version {
            self.late_reads += 1;
            return Err(RemoteError::Changed);
        }
        if self.modify_at.is_some_and(|at| offset >= at) {
            self.modify_at = None;
            self.data[0] ^= 1;
            self.version += 1;
        }
        if self.damaged_reads > 0 {
            self.damaged_reads -= 1;
            return Err(RemoteError::Corrupt);
        }
        self.read_offsets.push(offset);
        let start = offset as usize;
        let n = buf.len().min(self.max_read).min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }

    fn list_page(&mut self, _: &str, _: u32) -> Result<Page, RemoteError> {
        unimplemented!()
    }

    fn reconnect(&mut self) -> Result<(), RemoteError> {
        if !self.can_reconnect {
            return Err(RemoteError::Disconnected);
        }
        self.connected = true;
        Ok(())
    }
}

fn sample(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
}

fn options() -> Options {
    Options { chunk_len: 1000, max_retries: 3 }
}

fn entries(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

/// Runs a download that must fail and leave the directory empty.
fn fails(mut mock: Mock) -> DownloadError {
    let dir = TempDir::new().unwrap();
    let err = download(&mut mock, PATH, &dir.path().join("out"), options()).unwrap_err();
    assert_eq!(entries(dir.path()), 0, "a failed download left files behind");
    err
}

#[test]
fn copies_files_of_boundary_sizes() {
    for len in [0, 1, 999, 1000, 1001, 10_000] {
        let dir = TempDir::new().unwrap();
        let dest = dir.path().join("データ.bin");
        let mut mock = Mock::new(sample(len));
        let report = download(&mut mock, PATH, &dest, options()).unwrap();
        assert_eq!(report.len, len as u64);
        assert_eq!(fs::read(&dest).unwrap(), mock.data);
        let modified = fs::metadata(&dest).unwrap().modified().unwrap();
        assert_eq!(modified.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(), MODIFIED);
        assert_eq!(entries(dir.path()), 1);
    }
}

#[test]
fn accepts_short_reads() {
    let dir = TempDir::new().unwrap();
    let dest = dir.path().join("out");
    let mut mock = Mock::new(sample(5000));
    mock.max_read = 7;
    download(&mut mock, PATH, &dest, options()).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), mock.data);
}

#[test]
fn continues_from_the_same_offset_after_disconnects() {
    let dir = TempDir::new().unwrap();
    let dest = dir.path().join("out");
    let mut mock = Mock::new(sample(20_000));
    mock.drop_every = Some(3);
    download(&mut mock, PATH, &dest, options()).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), mock.data);
    let expected: Vec<u64> = (0..20).map(|i| i * 1000).collect();
    assert_eq!(mock.read_offsets, expected, "no chunk may be skipped or sent twice");
}

#[test]
fn gives_up_when_the_console_stays_away() {
    let mut mock = Mock::new(sample(5000));
    mock.drop_every = Some(3);
    mock.can_reconnect = false;
    assert!(matches!(fails(mock), DownloadError::Remote(RemoteError::Disconnected)));
}

#[test]
fn repeats_damaged_reads() {
    let dir = TempDir::new().unwrap();
    let dest = dir.path().join("out");
    let mut mock = Mock::new(sample(5000));
    mock.damaged_reads = 3;
    download(&mut mock, PATH, &dest, options()).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), mock.data);
}

#[test]
fn gives_up_when_data_stays_damaged() {
    let mut mock = Mock::new(sample(5000));
    mock.damaged_reads = usize::MAX;
    assert!(matches!(fails(mock), DownloadError::Remote(RemoteError::Corrupt)));
}

#[test]
fn detects_a_source_that_changes() {
    // At the very end only the final check can notice.
    for (at, late_reads) in [(0, 1), (3000, 1), (4000, 0)] {
        let dir = TempDir::new().unwrap();
        let mut mock = Mock::new(sample(5000));
        mock.modify_at = Some(at);
        let err = download(&mut mock, PATH, &dir.path().join("out"), options()).unwrap_err();
        assert!(matches!(err, DownloadError::SourceChanged));
        assert_eq!(mock.late_reads, late_reads, "reading must stop at once");
        assert_eq!(entries(dir.path()), 0);
    }
}

#[test]
fn never_replaces_an_existing_file() {
    let dir = TempDir::new().unwrap();
    let dest = dir.path().join("out");
    fs::write(&dest, b"keep me").unwrap();
    let mut mock = Mock::new(sample(5000));
    let err = download(&mut mock, PATH, &dest, options()).unwrap_err();
    assert!(matches!(err, DownloadError::DestinationExists));
    assert_eq!(fs::read(&dest).unwrap(), b"keep me");
    assert_eq!(entries(dir.path()), 1);
}

#[test]
fn reports_a_missing_file() {
    let dir = TempDir::new().unwrap();
    let mut mock = Mock::new(sample(10));
    let err = download(&mut mock, "/other", &dir.path().join("out"), options()).unwrap_err();
    assert!(matches!(err, DownloadError::Remote(RemoteError::NotFound)));
}
