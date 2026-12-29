//! Changes the server hasn't heard about yet. They are written to disk before
//! they are sent, so a favourite set on a train still arrives.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lyre_library::Library;
use lyre_model::ItemId;
use lyre_server::{Client, ListenReport, ServerError};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Pending {
    Favorite { item: ItemId, favorite: bool },
    Listen(ListenReport),
}

const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// Queues a change and wakes the sender.
pub fn push(library: &Library, wake: &Notify, change: &Pending) -> lyre_library::Result<()> {
    let payload = serde_json::to_value(change).unwrap_or_default();
    library.outbox_push(&payload)?;
    wake.notify_one();
    Ok(())
}

/// Sends in order until cancelled. Sleeps without a timer while there is
/// nothing to send.
pub async fn run(library: Arc<Library>, client: Client, wake: Arc<Notify>) {
    let mut wait = Duration::from_secs(2);
    loop {
        match drain(&library, &client).await {
            Drained::Empty => {
                wait = Duration::from_secs(2);
                wake.notified().await;
            }
            Drained::Offline => {
                tokio::select! {
                    () = wake.notified() => {}
                    () = tokio::time::sleep(wait) => {}
                }
                wait = (wait * 2).min(LONGEST_WAIT);
            }
            Drained::SignedOut => return,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Drained {
    Empty,
    Offline,
    SignedOut,
}

pub async fn drain(library: &Arc<Library>, client: &Client) -> Drained {
    loop {
        let next = read(library, |l| l.outbox(1)).await;
        let Some(item) = next.and_then(|items| items.into_iter().next()) else {
            return Drained::Empty;
        };
        let seq = item.seq;
        let sent = match serde_json::from_value::<Pending>(item.payload) {
            Ok(Pending::Favorite { item, favorite }) => {
                client.set_favorite(item, favorite).await.map(drop)
            }
            Ok(Pending::Listen(listen)) => client.report_listen(&listen).await,
            Err(error) => {
                tracing::warn!(%error, "dropping an outbox entry this version can't read");
                Ok(())
            }
        };
        match sent {
            Ok(()) => {}
            Err(ServerError::Unauthorized) => return Drained::SignedOut,
            Err(error) if error.is_transient() => {
                read(library, move |l| l.outbox_failed(seq)).await;
                return Drained::Offline;
            }
            // Refused for good: the item is gone, or it was already recorded.
            Err(error) => tracing::info!(%error, "the server refused a queued change"),
        }
        if read(library, move |l| l.outbox_done(seq)).await.is_none() {
            // Without this the same entry would be sent forever.
            return Drained::Offline;
        }
    }
}

/// Favourites set here that the server hasn't confirmed. Whatever a sync
/// fetched for these items is older than the listener's choice.
pub fn favorites(library: &Library) -> lyre_library::Result<HashMap<ItemId, bool>> {
    let mut unsent = HashMap::new();
    for item in library.outbox(u32::MAX)? {
        if let Ok(Pending::Favorite { item, favorite }) = serde_json::from_value(item.payload) {
            unsent.insert(item, favorite);
        }
    }
    Ok(unsent)
}

/// Runs a library call off the async threads. None after logging an error.
pub(crate) async fn read<T: Send + 'static>(
    library: &Arc<Library>,
    call: impl FnOnce(&Library) -> lyre_library::Result<T> + Send + 'static,
) -> Option<T> {
    let library = library.clone();
    match tokio::task::spawn_blocking(move || call(&library)).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            tracing::error!(%error, "library call failed");
            None
        }
        Err(error) => {
            tracing::error!(%error, "library call panicked");
            None
        }
    }
}
