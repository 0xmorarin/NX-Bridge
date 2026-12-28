use std::collections::HashSet;

use crate::download::retrying;
use crate::{Entry, Remote, RemoteError};

/// Largest folder that can be listed, which bounds the memory used.
pub const MAX_ENTRIES: u32 = 65_536;

/// Lists every entry of the folder `path`, in the console's order.
///
/// A folder that changes meanwhile is listed again from the start. Only
/// changes that alter the number of entries or repeat a name are noticed.
/// Fails with [`RemoteError::Changed`] if it never stays the same.
pub fn list<R: Remote>(remote: &mut R, path: &str, max_retries: u32) -> Result<Vec<Entry>, RemoteError> {
    for _ in 0..=max_retries {
        if let Some(entries) = list_once(remote, path, max_retries)? {
            return Ok(entries);
        }
    }
    Err(RemoteError::Changed)
}

/// Returns `None` if the folder changed between pages.
fn list_once<R: Remote>(
    remote: &mut R,
    path: &str,
    max_retries: u32,
) -> Result<Option<Vec<Entry>>, RemoteError> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut total = None;
    loop {
        let first = entries.len() as u32;
        let page = match retrying(remote, max_retries, |r| r.list_page(path, first)) {
            Err(RemoteError::Changed) => return Ok(None),
            page => page?,
        };
        if page.total > MAX_ENTRIES {
            return Err(RemoteError::Failed("the folder has too many entries".into()));
        }
        if *total.get_or_insert(page.total) != page.total {
            return Ok(None);
        }
        let left = (page.total - first) as usize;
        if page.entries.len() > left || (page.entries.is_empty() && left > 0) {
            return Err(RemoteError::Failed("unexpected reply: wrong number of entries".into()));
        }
        entries.extend(page.entries);
        if entries.len() == page.total as usize {
            break;
        }
    }
    let mut names = HashSet::new();
    let unique = entries.iter().all(|e| names.insert(&e.name));
    Ok(unique.then_some(entries))
}
