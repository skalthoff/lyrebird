//! Keeps the local library equal to the server's.
//!
//! The server offers changes since a moment, but no list of deletions, and it
//! doesn't mark a track as changed when it measures its loudness or when a
//! playlist's songs change. So there are three passes: a full import, once a
//! week; the ids of everything, once a day; and the changes, whenever the
//! server says there are some or the connection comes back.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt, stream};
use lyre_library::{Batch, Changed, Kind, Library};
use lyre_model::{ItemId, Playlist, UserData};
use lyre_server::{AudioCache, Client, ItemPage, Page, ServerError, SocketEvent};
use tokio::sync::mpsc;

use crate::outbox::{self, Confirmed, read};

const PAGE: u32 = 1000;
/// Requests in flight during an import.
const AT_ONCE: usize = 3;
/// How often a list that changes while it is read is read again.
const TRIES: u32 = 3;
/// Asked for again on every pass, to cover clock steps and saves that were
/// under way.
const OVERLAP: i64 = 120;
const DAY: i64 = 24 * 60 * 60;
/// Bursts of "something changed" become one pass.
const SETTLE: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(300);

const CHECKPOINT: &str = "sync.checkpoint";
const IMPORTED_AT: &str = "sync.imported_at";
const RECONCILED_AT: &str = "sync.reconciled_at";

/// How many rows the listing had that wasn't believed.
fn refused_key(kind: Kind) -> &'static str {
    match kind {
        Kind::Track => "sync.refused.tracks",
        Kind::Album => "sync.refused.albums",
        Kind::Artist => "sync.refused.artists",
        Kind::Playlist => "sync.refused.playlists",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncPhase {
    /// Everything known is applied.
    UpToDate,
    /// The first import, or the weekly one.
    Importing {
        done: u64,
        total: u64,
    },
    Checking,
    /// The library still works; it may be behind.
    Offline {
        reason: String,
    },
    SignedOut,
}

#[derive(Debug)]
pub enum Wake {
    Socket(SocketEvent),
    /// The listener asked.
    Refresh,
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error("the local library can't be written")]
    Library,
}

type Result<T> = std::result::Result<T, SyncError>;

pub struct Sync<F> {
    pub client: Client,
    pub library: Arc<Library>,
    pub cache: Arc<AudioCache>,
    pub confirmed: Confirmed,
    pub notify: F,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    Phase(SyncPhase),
    Changed(Changed),
    UserData,
}

impl<F: Fn(Note) + Send + std::marker::Sync> Sync<F> {
    /// Runs until the sender is dropped or the sign-in ends.
    pub async fn run(self, mut wakes: mpsc::UnboundedReceiver<Wake>) {
        let mut wait = Duration::from_secs(5);
        let mut due = true;
        loop {
            if due {
                match self.pass().await {
                    Ok(()) => {
                        due = false;
                        wait = Duration::from_secs(5);
                        (self.notify)(Note::Phase(SyncPhase::UpToDate));
                    }
                    Err(SyncError::Server(ServerError::Unauthorized)) => {
                        (self.notify)(Note::Phase(SyncPhase::SignedOut));
                        return;
                    }
                    Err(error) => {
                        tracing::info!(%error, "sync will try again");
                        (self.notify)(Note::Phase(SyncPhase::Offline {
                            reason: error.to_string(),
                        }));
                    }
                }
            }
            // A pass still owed is retried on a timer. Otherwise nothing runs
            // until the server or the listener says so, except the daily pass.
            let sleep = if due {
                wait
            } else {
                Duration::from_secs(DAY as u64)
            };
            let first = tokio::select! {
                wake = wakes.recv() => match wake {
                    Some(wake) => Some(wake),
                    None => return,
                },
                () = tokio::time::sleep(sleep) => None,
            };
            match first {
                None => {
                    if due {
                        wait = (wait * 2).min(LONGEST_WAIT);
                    }
                    due = true;
                }
                Some(wake) => {
                    due |= self.take(wake).await;
                    if due {
                        tokio::time::sleep(SETTLE).await;
                        while let Ok(more) = wakes.try_recv() {
                            self.take(more).await;
                        }
                    }
                }
            }
        }
    }

    /// Applies what a wake says by itself. True when a pass has to find out
    /// the rest.
    async fn take(&self, wake: Wake) -> bool {
        match wake {
            // After a disconnect, because the sign-in may be what ended.
            Wake::Refresh | Wake::Socket(SocketEvent::Connected | SocketEvent::Disconnected) => {
                true
            }
            Wake::Socket(SocketEvent::LibraryChanged {
                added,
                updated,
                removed,
            }) => {
                if !removed.is_empty()
                    && read(&self.library, move |l| l.remove(&removed))
                        .await
                        .unwrap_or(0)
                        > 0
                {
                    (self.notify)(Note::Changed(Changed {
                        tracks: 1,
                        albums: 1,
                        artists: 1,
                        playlists: 1,
                    }));
                }
                !added.is_empty() || !updated.is_empty()
            }
            Wake::Socket(SocketEvent::UserDataChanged(rows)) => self.user_data(rows).await.is_err(),
        }
    }

    pub async fn pass(&self) -> Result<()> {
        self.confirmed.clear();
        let done = self.catch_up().await;
        self.confirmed.clear();
        done
    }

    async fn catch_up(&self) -> Result<()> {
        let now = self.client.server_time().await?;
        let since = self.number(CHECKPOINT).await?;
        let imported = self.number(IMPORTED_AT).await?;
        match (since, imported) {
            (Some(since), Some(imported)) if now - imported < 7 * DAY => {
                (self.notify)(Note::Phase(SyncPhase::Checking));
                self.changes(since - OVERLAP).await?;
            }
            _ => {
                self.import().await?;
                self.store(IMPORTED_AT, now).await?;
            }
        }
        // What follows keeps its own books, so if it fails, none of this has
        // to be done again.
        self.store(CHECKPOINT, now).await?;
        self.playlists().await?;
        let reconciled = self.number(RECONCILED_AT).await?;
        if reconciled.is_none_or(|at| now - at >= DAY) {
            match self.reconcile().await {
                Ok(()) => self.store(RECONCILED_AT, now).await?,
                // While the server scans its files, its lists don't hold still
                // for long enough. The next pass tries again.
                Err(SyncError::Server(ServerError::Malformed(what))) => {
                    tracing::info!(what, "what was deleted stays for now");
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn import(&self) -> Result<()> {
        let one = Page {
            start: 0,
            limit: 1,
            changed_since: None,
        };
        let (albums, artists, tracks) = tokio::try_join!(
            self.client.albums(one),
            self.client.artists(one),
            self.client.tracks(one)
        )?;
        let total = u64::from(albums.total) + u64::from(artists.total) + u64::from(tracks.total);
        let mut done = 0;
        let mut step = |rows: u32| {
            done += u64::from(rows);
            (self.notify)(Note::Phase(SyncPhase::Importing {
                done: done.min(total),
                total,
            }));
        };
        step(0);
        // Albums first: they are what the first screen shows.
        self.every_page(
            albums.total,
            |p| self.client.albums(p),
            album_batch,
            &mut step,
        )
        .await?;
        self.every_page(
            artists.total,
            |p| self.client.artists(p),
            artist_batch,
            &mut step,
        )
        .await?;
        self.every_page(
            tracks.total,
            |p| self.client.tracks(p),
            track_batch,
            &mut step,
        )
        .await
    }

    /// Rows that come or go meanwhile move others across a page's border, so
    /// the list is read again if its length changed.
    async fn every_page<T, Fut>(
        &self,
        mut total: u32,
        fetch: impl Fn(Page) -> Fut,
        batch: fn(Vec<T>) -> Batch,
        step: &mut impl FnMut(u32),
    ) -> Result<()>
    where
        Fut: Future<Output = lyre_server::Result<ItemPage<T>>>,
    {
        for attempt in 0..TRIES {
            let starts = (0..total.div_ceil(PAGE)).map(|n| n * PAGE);
            let mut pages = stream::iter(starts)
                .map(|start| {
                    fetch(Page {
                        start,
                        limit: PAGE,
                        changed_since: None,
                    })
                })
                .buffered(AT_ONCE);
            let mut latest = total;
            while let Some(page) = pages.try_next().await? {
                latest = page.total;
                self.apply(batch(page.items)).await?;
                if attempt == 0 {
                    step(page.returned);
                }
            }
            if latest == total {
                break;
            }
            total = latest;
        }
        Ok(())
    }

    async fn changes(&self, since: i64) -> Result<()> {
        self.changed_pages(since, |p| self.client.artists(p), artist_batch)
            .await?;
        self.changed_pages(since, |p| self.client.albums(p), album_batch)
            .await?;
        self.changed_pages(since, |p| self.client.tracks(p), track_batch)
            .await?;
        let rows = self.client.user_data_since(since).await?;
        self.user_data(rows).await
    }

    async fn changed_pages<T, Fut>(
        &self,
        since: i64,
        fetch: impl Fn(Page) -> Fut,
        batch: fn(Vec<T>) -> Batch,
    ) -> Result<()>
    where
        Fut: Future<Output = lyre_server::Result<ItemPage<T>>>,
    {
        let mut start = 0;
        let mut total = 0;
        let mut tries_left = TRIES;
        loop {
            let page = fetch(Page {
                start,
                limit: PAGE,
                changed_since: Some(since),
            })
            .await?;
            let shrank = page.total < total;
            total = page.total;
            start += page.returned;
            let last = page.returned == 0 || start >= total;
            self.apply(batch(page.items)).await?;
            if shrank && tries_left > 0 {
                // A row before this page is gone, and one after it moved up.
                tries_left -= 1;
                start = 0;
            } else if last {
                return Ok(());
            }
        }
    }

    /// The list is short, so it is fetched whole; songs only for playlists
    /// whose own date moved. A new name or cover doesn't move it.
    async fn playlists(&self) -> Result<()> {
        let playlists = self.client.playlists().await?;
        let known: HashMap<ItemId, Option<i64>> = self
            .local(|l| l.playlists())
            .await?
            .into_iter()
            .map(|p| (p.id, p.changed_at))
            .collect();
        let same = |p: &Playlist| p.changed_at.is_some() && known.get(&p.id) == Some(&p.changed_at);
        self.apply(Batch {
            playlists: playlists.iter().filter(|p| same(p)).cloned().collect(),
            ..Batch::default()
        })
        .await?;
        for playlist in playlists.iter().filter(|p| !same(p)) {
            let id = playlist.id;
            let entries = match self.client.playlist_entries(id).await {
                Ok(entries) => entries,
                // Deleted, or made private, since the list was fetched.
                Err(ServerError::NotFound | ServerError::Forbidden) => continue,
                Err(error) => return Err(error.into()),
            };
            // The date goes in last. Until it does, the songs are fetched
            // again.
            self.local(move |l| l.set_playlist_entries(id, &entries))
                .await?;
            self.apply(Batch {
                playlists: vec![playlist.clone()],
                ..Batch::default()
            })
            .await?;
        }
        let present: Vec<ItemId> = playlists.iter().map(|p| p.id).collect();
        self.reconcile_kind(Kind::Playlist, present).await
    }

    async fn reconcile(&self) -> Result<()> {
        let albums = self.client.ids("MusicAlbum").await?;
        self.reconcile_kind(Kind::Album, albums).await?;
        let tracks = self.client.ids("Audio").await?;
        self.reconcile_kind(Kind::Track, tracks).await?;
        let artists = self.client.ids("MusicArtist").await?;
        self.reconcile_kind(Kind::Artist, artists).await
    }

    async fn reconcile_kind(&self, kind: Kind, present: Vec<ItemId>) -> Result<()> {
        // A listing that would remove most of the library is only believed when
        // it comes a second time.
        let rows = i64::try_from(present.len()).unwrap_or(i64::MAX);
        let certain = self.number(refused_key(kind)).await? == Some(rows);
        let done = self
            .local(move |l| l.reconcile(kind, &present, certain))
            .await?;
        match done {
            Some(0) => {}
            Some(n) => {
                tracing::info!(?kind, n, "removed what the server no longer has");
                (self.notify)(Note::Changed(Changed {
                    tracks: if kind == Kind::Track { n } else { 0 },
                    albums: if kind == Kind::Album { n } else { 0 },
                    artists: if kind == Kind::Artist { n } else { 0 },
                    playlists: if kind == Kind::Playlist { n } else { 0 },
                }));
            }
            None => {
                tracing::warn!(?kind, "this listing would remove most of the library");
                self.store(refused_key(kind), rows).await?;
            }
        }
        Ok(())
    }

    async fn apply(&self, mut batch: Batch) -> Result<()> {
        if batch.tracks.is_empty()
            && batch.albums.is_empty()
            && batch.artists.is_empty()
            && batch.playlists.is_empty()
        {
            return Ok(());
        }
        let (confirmed, cache) = (self.confirmed.clone(), self.cache.clone());
        let changed = self
            .local(move |l| {
                for track in &batch.tracks {
                    // Another file has taken its place, such as a better rip.
                    let kept = cache.size_of(track.id);
                    if kept.is_some() && track.size.is_some() && kept != track.size {
                        cache.remove(track.id);
                    }
                }
                let chosen = outbox::favorites(l, &confirmed)?;
                let rows = batch.tracks.iter_mut().map(|t| (t.id, &mut t.user));
                let rows = rows.chain(batch.albums.iter_mut().map(|a| (a.id, &mut a.user)));
                for (id, user) in rows.chain(batch.artists.iter_mut().map(|a| (a.id, &mut a.user)))
                {
                    if let Some(&favorite) = chosen.get(&id) {
                        user.favorite = favorite;
                    }
                }
                l.apply(&batch)
            })
            .await?;
        if changed != Changed::default() {
            (self.notify)(Note::Changed(changed));
        }
        Ok(())
    }

    async fn user_data(&self, mut rows: Vec<(ItemId, UserData)>) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let confirmed = self.confirmed.clone();
        let changed = self
            .local(move |l| {
                let chosen = outbox::favorites(l, &confirmed)?;
                for (id, user) in &mut rows {
                    if let Some(&favorite) = chosen.get(id) {
                        user.favorite = favorite;
                    }
                }
                l.apply_user_data(&rows)
            })
            .await?;
        if changed > 0 {
            (self.notify)(Note::UserData);
        }
        Ok(())
    }

    async fn local<T: Send + 'static>(
        &self,
        call: impl FnOnce(&Library) -> lyre_library::Result<T> + Send + 'static,
    ) -> Result<T> {
        read(&self.library, call).await.ok_or(SyncError::Library)
    }

    async fn number(&self, key: &'static str) -> Result<Option<i64>> {
        Ok(self
            .local(move |l| l.state(key))
            .await?
            .and_then(|text| text.parse().ok()))
    }

    async fn store(&self, key: &'static str, value: i64) -> Result<()> {
        self.local(move |l| l.set_state(key, &value.to_string()))
            .await
    }
}

fn track_batch(tracks: Vec<lyre_model::Track>) -> Batch {
    Batch {
        tracks,
        ..Batch::default()
    }
}

fn album_batch(albums: Vec<lyre_model::Album>) -> Batch {
    Batch {
        albums,
        ..Batch::default()
    }
}

fn artist_batch(artists: Vec<lyre_model::Artist>) -> Batch {
    Batch {
        artists,
        ..Batch::default()
    }
}
