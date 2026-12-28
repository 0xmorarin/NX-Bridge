use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nxbridge_core::{Entry, Meta, Remote, RemoteError, Volume, list, retrying};

/// Folders whose listing is remembered.
const MAX_CACHED: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Path on the console, spelled as the console spells it.
    pub path: String,
    pub is_dir: bool,
    pub meta: Meta,
}

/// The path of something that is open. It changes when that is moved.
pub type Place = Arc<Mutex<String>>;

/// Something that is open, and what was known of it at that time.
pub struct Open {
    pub path: Place,
    pub is_dir: bool,
    pub meta: Meta,
}

impl Open {
    pub fn new(node: Node) -> Self {
        Self { path: Arc::new(Mutex::new(node.path)), is_dir: node.is_dir, meta: node.meta }
    }

    pub fn node(&self) -> Node {
        let path = self.path.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Node { path, is_dir: self.is_dir, meta: self.meta }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LookupError {
    /// The folder exists but has no such entry.
    NoName,
    /// A folder on the way does not exist.
    NoPath,
    Remote(RemoteError),
}

/// The console's files, addressed the way Windows does it.
pub struct Tree<R> {
    remote: R,
    max_retries: u32,
    /// How long a listing is reused. Opening one file looks up every folder on
    /// its path, so without this each step would ask the console again.
    ttl: Duration,
    cache: HashMap<String, (Instant, Arc<[Entry]>)>,
    volume: Option<(Instant, Volume)>,
}

pub fn fold(name: &str) -> impl Iterator<Item = char> {
    name.chars().map(|c| {
        let mut upper = c.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(u), None) => u,
            _ => c,
        }
    })
}

/// Names that Windows programs could not open are left out of the drive.
pub fn is_usable(name: &str) -> bool {
    !name.ends_with(['.', ' ']) && !name.contains(|c: char| c < ' ' || "<>\"|?*".contains(c))
}

impl<R: Remote> Tree<R> {
    pub fn new(remote: R, max_retries: u32, ttl: Duration) -> Self {
        Self { remote, max_retries, ttl, cache: HashMap::new(), volume: None }
    }

    /// Forgets the listings, as something changed.
    #[cfg(feature = "writing")]
    pub fn forget(&mut self) {
        self.cache.clear();
    }

    /// Does something with the console that may change what is there. Also passes
    /// on how many retries are allowed.
    #[cfg(feature = "writing")]
    pub fn change<T>(&mut self, op: impl FnOnce(&mut R, u32) -> T) -> T {
        self.cache.clear();
        op(&mut self.remote, self.max_retries)
    }

    /// Lists a folder given its path on the console.
    pub fn entries(&mut self, path: &str) -> Result<Arc<[Entry]>, RemoteError> {
        let ttl = self.ttl;
        self.cache.retain(|_, (at, _)| at.elapsed() < ttl);
        if let Some((_, entries)) = self.cache.get(path) {
            return Ok(entries.clone());
        }
        let mut entries = list(&mut self.remote, path, self.max_retries)?;
        entries.retain(|e| is_usable(&e.name));
        let entries: Arc<[Entry]> = entries.into();
        if self.cache.len() < MAX_CACHED {
            self.cache.insert(path.into(), (Instant::now(), entries.clone()));
        }
        Ok(entries)
    }

    /// Finds a file or folder by its path on the drive, such as `\a\b`.
    pub fn find(&mut self, path: &str) -> Result<Node, LookupError> {
        let root = Meta { len: 0, version: 0, modified: 0 };
        let mut node = Node { path: "/".into(), is_dir: true, meta: root };
        let mut names = path.split('\\').filter(|n| !n.is_empty()).peekable();
        while let Some(name) = names.next() {
            let missing = if names.peek().is_some() { LookupError::NoPath } else { LookupError::NoName };
            let entries = match self.entries(&node.path) {
                Ok(entries) => entries,
                Err(RemoteError::NotFound) => return Err(LookupError::NoPath),
                Err(e) => return Err(LookupError::Remote(e)),
            };
            let Some(entry) = entries.iter().find(|e| fold(&e.name).eq(fold(name))) else {
                return Err(missing);
            };
            if names.peek().is_some() && !entry.is_dir {
                return Err(LookupError::NoPath);
            }
            if !node.path.ends_with('/') {
                node.path.push('/');
            }
            node.path.push_str(&entry.name);
            (node.is_dir, node.meta) = (entry.is_dir, entry.meta);
        }
        Ok(node)
    }

    /// The console's storage size; the last known one while it is away.
    pub fn volume(&mut self) -> Result<Volume, RemoteError> {
        match self.volume {
            Some((at, volume)) if at.elapsed() < self.ttl => return Ok(volume),
            _ => {}
        }
        match (retrying(&mut self.remote, self.max_retries, |r| r.volume()), self.volume) {
            (Ok(volume), _) => {
                self.volume = Some((Instant::now(), volume));
                Ok(volume)
            }
            (Err(_), Some((_, volume))) => Ok(volume),
            (Err(e), None) => Err(e),
        }
    }

    /// Fills `buf` from `offset`, stopping early only at the end of the file.
    pub fn read(
        &mut self,
        path: &str,
        version: u64,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, RemoteError> {
        let mut done = 0;
        while done < buf.len() {
            let n = retrying(&mut self.remote, self.max_retries, |r| {
                r.read_range(path, version, offset + done as u64, &mut buf[done..])
            });
            if n == Err(RemoteError::Changed) {
                // Opening the file again must find the new version.
                self.cache.clear();
            }
            let n = n?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nxbridge_core::Page;

    /// Has `/Games/Save Data/ファイル.bin`, and counts listings.
    struct Fake(u32);

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry { name: name.into(), is_dir, meta: Meta { len: 5, version: 1, modified: 0 } }
    }

    impl Remote for Fake {
        fn stat(&mut self, _: &str) -> Result<Meta, RemoteError> {
            unimplemented!()
        }
        fn volume(&mut self) -> Result<Volume, RemoteError> {
            unimplemented!()
        }
        fn read_at(
            &mut self,
            _: &str,
            version: u64,
            offset: u64,
            buf: &mut [u8],
        ) -> Result<usize, RemoteError> {
            if version != 1 {
                return Err(RemoteError::Changed);
            }
            // Two bytes at a time.
            let data = &b"hello"[offset.min(5) as usize..];
            let n = data.len().min(buf.len()).min(2);
            buf[..n].copy_from_slice(&data[..n]);
            Ok(n)
        }
        fn list_page(&mut self, path: &str, _: u32) -> Result<Page, RemoteError> {
            self.0 += 1;
            let entries = match path {
                "/" => vec![entry("Games", true), entry("bad.", false), entry("a?b", false)],
                "/Games" => vec![entry("Save Data", true)],
                "/Games/Save Data" => vec![entry("ファイル.bin", false)],
                _ => return Err(RemoteError::NotFound),
            };
            Ok(Page { total: entries.len() as u32, entries })
        }
        fn reconnect(&mut self) -> Result<(), RemoteError> {
            Ok(())
        }
    }

    fn tree(ttl: Duration) -> Tree<Fake> {
        Tree::new(Fake(0), 1, ttl)
    }

    #[test]
    fn finds_paths_whatever_their_case() {
        let mut t = tree(Duration::from_secs(60));
        assert_eq!(t.find("\\").unwrap().path, "/");
        let node = t.find("\\GAMES\\save data\\ファイル.BIN").unwrap();
        assert_eq!((node.path.as_str(), node.is_dir), ("/Games/Save Data/ファイル.bin", false));
    }

    #[test]
    fn tells_missing_names_from_missing_folders() {
        let mut t = tree(Duration::from_secs(60));
        assert_eq!(t.find("\\Games\\none"), Err(LookupError::NoName));
        assert_eq!(t.find("\\none\\file"), Err(LookupError::NoPath));
        assert_eq!(t.find("\\Games\\Save Data\\ファイル.bin\\x"), Err(LookupError::NoPath));
    }

    #[test]
    fn leaves_out_names_windows_cannot_open() {
        assert_eq!(tree(Duration::ZERO).entries("/").unwrap().len(), 1);
    }

    #[test]
    fn remembers_listings_for_a_while() {
        let mut t = tree(Duration::from_secs(60));
        t.find("\\Games\\Save Data").unwrap();
        t.find("\\Games\\Save Data").unwrap();
        assert_eq!(t.remote.0, 2);
        let mut t = tree(Duration::ZERO);
        t.find("\\Games\\Save Data").unwrap();
        t.find("\\Games\\Save Data").unwrap();
        assert_eq!(t.remote.0, 4);
    }

    #[test]
    fn joins_short_reads() {
        let mut buf = [0; 9];
        assert_eq!(tree(Duration::ZERO).read("/f", 1, 1, &mut buf), Ok(4));
        assert_eq!(&buf[..4], b"ello");
    }

    #[test]
    fn forgets_listings_when_a_file_changed() {
        let mut t = tree(Duration::from_secs(60));
        t.find("\\Games").unwrap();
        assert_eq!(t.read("/f", 2, 0, &mut [0; 5]), Err(RemoteError::Changed));
        t.find("\\Games").unwrap();
        assert_eq!(t.remote.0, 2);
    }
}
