//! Changes the server hasn't heard about yet. They are written to disk before
//! they are sent, so a favourite set on a train still arrives.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lyre_library::Library;
use lyre_model::ItemId;
use lyre_server::{Client, ListenReport, ServerError};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Pending {
    Favorite { item: ItemId, favorite: bool },
    Listen(ListenReport),
}

const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// Favourites the server confirmed while a sync pass is under way. What the
/// pass fetched before that still says otherwise.
#[derive(Clone, Default)]
pub struct Confirmed(Arc<Mutex<HashMap<ItemId, bool>>>);

impl Confirmed {
    pub fn clear(&self) {
        self.0.lock().clear();
    }
}

/// Queues a change and wakes the sender.
pub fn push(library: &Library, wake: &Notify, change: &Pending) -> lyre_library::Result<()> {
    let payload = serde_json::to_value(change).unwrap_or_default();
    library.outbox_push(&payload)?;
    wake.notify_one();
    Ok(())
}

/// Sends in order until cancelled. Sleeps without a timer while there is
/// nothing to send.
pub async fn run(library: Arc<Library>, client: Client, wake: Arc<Notify>, confirmed: Confirmed) {
    let mut wait = Duration::from_secs(2);
    loop {
        match drain(&library, &client, &confirmed).await {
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

pub async fn drain(library: &Arc<Library>, client: &Client, confirmed: &Confirmed) -> Drained {
    loop {
        let next = read(library, |l| l.outbox(1)).await;
        let Some(item) = next.and_then(|items| items.into_iter().next()) else {
            return Drained::Empty;
        };
        let seq = item.seq;
        let sent = match serde_json::from_value::<Pending>(item.payload) {
            Ok(Pending::Favorite { item, favorite }) => {
                let sent = client.set_favorite(item, favorite).await;
                if sent.is_ok() {
                    confirmed.0.lock().insert(item, favorite);
                }
                sent.map(drop)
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
            // A hotspot or a proxy can answer too, and says no to everything.
            Err(_) if !client.is_there().await => {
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

/// Favourites set here that the server hasn't confirmed, or only just.
/// Whatever a sync fetched for these items is older than the listener's
/// choice.
pub fn favorites(
    library: &Library,
    confirmed: &Confirmed,
) -> lyre_library::Result<HashMap<ItemId, bool>> {
    let unsent = library.outbox(u32::MAX)?;
    // Read second: an entry is confirmed first and leaves the outbox then.
    let mut chosen = confirmed.0.lock().clone();
    for item in unsent {
        if let Ok(Pending::Favorite { item, favorite }) = serde_json::from_value(item.payload) {
            chosen.insert(item, favorite);
        }
    }
    Ok(chosen)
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
