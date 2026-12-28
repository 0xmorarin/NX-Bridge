use crate::download::retrying;
use crate::{RemoteError, Store, TrashItem};

/// Does something that must not be done twice, with a ticket that `act` passes on.
///
/// If the answer is lost, the console is asked for it again. The result is
/// [`RemoteError::Unknown`] if it cannot tell any more, or cannot be reached.
/// Nothing is concluded from what is or is not there by then, as that can be the
/// work of others.
pub fn once<S: Store, T>(
    remote: &mut S,
    max_retries: u32,
    mut act: impl FnMut(&mut S, u64) -> Result<T, RemoteError>,
) -> Result<T, RemoteError> {
    let mut lost_tickets = 0;
    loop {
        let ticket = retrying(remote, max_retries, |r| r.ticket())?;
        let mut tries = 0;
        let result = retrying(remote, max_retries, |r| {
            tries += 1;
            act(r, ticket)
        });
        match result {
            // It was only sent once, so nothing happened. The console may have been
            // restarted right after it gave out the ticket.
            Err(RemoteError::Unknown) if tries == 1 && lost_tickets < 3 => lost_tickets += 1,
            Err(RemoteError::Disconnected) => return Err(RemoteError::Unknown),
            result => return result,
        }
    }
}

/// Lists all of the trash. Starts again if it changes meanwhile.
pub fn list_trash<S: Store>(remote: &mut S, max_retries: u32) -> Result<Vec<TrashItem>, RemoteError> {
    for _ in 0..5 {
        let first = retrying(remote, max_retries, |r| r.trash_page(0))?;
        let (mut items, mut next) = (first.items, first.next);
        let is_same = loop {
            let Some(at) = next else { break true };
            let page = retrying(remote, max_retries, |r| r.trash_page(at))?;
            if page.changes != first.changes {
                break false;
            }
            items.extend(page.items);
            next = page.next;
        };
        if is_same {
            return Ok(items);
        }
    }
    Err(RemoteError::Failed("the trash keeps changing".into()))
}
