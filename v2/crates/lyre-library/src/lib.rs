//! The whole catalogue on disk. Every screen reads from here, never from the
//! network, so sorting, filtering, counts and search always cover the entire
//! library. One database file per server and user.
//!
//! Blocking: call it off the main thread. Reads run beside a write.

use std::path::Path;

use lyre_model::{Album, Artist, ItemId, Playlist, PlaylistEntry, Track, UserData};

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("library database: {0}")]
    Database(#[from] rusqlite::Error),
    /// Written by a newer version of the app.
    #[error("the library was written by a newer version of Lyrebird")]
    TooNew,
}

pub type Result<T> = std::result::Result<T, LibraryError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sort {
    /// Ignores a leading article, case and accents.
    Name,
    /// Artist, then year, then album order.
    Artist,
    Year,
    Added,
    PlayCount,
    LastPlayed,
}

/// Shared by every windowed list. Every field left at its default lets
/// everything through.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub favorites: bool,
    pub artist: Option<ItemId>,
    pub genre: Option<String>,
    pub years: Option<(i32, i32)>,
    pub lossless: bool,
    /// Above 48 kHz or above 16 bits.
    pub hi_res: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub sort: Sort,
    pub descending: bool,
    pub filter: Filter,
}

/// A–Z rail: where each letter starts in a name-sorted list. '#' holds the
/// rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub letter: char,
    pub offset: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Track,
    Album,
    Artist,
    Playlist,
}

/// Rows from one page of a sync. Existing rows are replaced; unchanged ones
/// cost nothing and aren't reported as changed.
#[derive(Debug, Clone, Default)]
pub struct Batch {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changed {
    pub tracks: usize,
    pub albums: usize,
    pub artists: usize,
    pub playlists: usize,
}

/// Something the server must hear about, kept until it has.
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxItem {
    pub seq: i64,
    /// Opaque to the library; `lyre-core` defines it.
    pub payload: serde_json::Value,
    pub attempts: u32,
}

pub struct Library {}

impl Library {
    pub fn open(_file: &Path) -> Result<Self> {
        todo!()
    }

    // Sync

    pub fn apply(&self, _batch: &Batch) -> Result<Changed> {
        todo!()
    }

    pub fn apply_user_data(&self, _rows: &[(ItemId, UserData)]) -> Result<usize> {
        todo!()
    }

    pub fn set_playlist_entries(
        &self,
        _playlist: ItemId,
        _entries: &[PlaylistEntry],
    ) -> Result<()> {
        todo!()
    }

    pub fn remove(&self, _ids: &[ItemId]) -> Result<usize> {
        todo!()
    }

    /// Deletes every row of `kind` whose id is not in `present`: the only way
    /// to notice what was deleted while the app was closed. Refuses, by
    /// returning Ok(None), when that would remove more than half of a library
    /// of over 100 rows, which means the listing was wrong.
    pub fn reconcile(&self, _kind: Kind, _present: &[ItemId]) -> Result<Option<usize>> {
        todo!()
    }

    pub fn state(&self, _key: &str) -> Result<Option<String>> {
        todo!()
    }

    pub fn set_state(&self, _key: &str, _value: &str) -> Result<()> {
        todo!()
    }

    // Lists

    pub fn count(&self, _kind: Kind, _filter: &Filter) -> Result<u64> {
        todo!()
    }

    pub fn tracks(&self, _query: &Query, _offset: u64, _limit: u32) -> Result<Vec<Track>> {
        todo!()
    }

    pub fn albums(&self, _query: &Query, _offset: u64, _limit: u32) -> Result<Vec<Album>> {
        todo!()
    }

    pub fn artists(&self, _query: &Query, _offset: u64, _limit: u32) -> Result<Vec<Artist>> {
        todo!()
    }

    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        todo!()
    }

    pub fn sections(&self, _kind: Kind, _filter: &Filter) -> Result<Vec<Section>> {
        todo!()
    }

    /// Every id the query matches, in order: what "play all" and "shuffle"
    /// queue, however large the list is.
    pub fn track_ids(&self, _query: &Query) -> Result<Vec<ItemId>> {
        todo!()
    }

    pub fn genres(&self) -> Result<Vec<(String, u64)>> {
        todo!()
    }

    // Single items

    pub fn track(&self, _id: ItemId) -> Result<Option<Track>> {
        todo!()
    }

    /// In the order asked for; ids that aren't in the library are left out.
    pub fn tracks_by_id(&self, _ids: &[ItemId]) -> Result<Vec<Track>> {
        todo!()
    }

    pub fn album(&self, _id: ItemId) -> Result<Option<Album>> {
        todo!()
    }

    pub fn artist(&self, _id: ItemId) -> Result<Option<Artist>> {
        todo!()
    }

    /// By disc, then number, then title.
    pub fn album_tracks(&self, _album: ItemId) -> Result<Vec<Track>> {
        todo!()
    }

    /// The album's own gain, or the duration-weighted mean energy of its
    /// tracks' gains when the server has none.
    pub fn album_gain_db(&self, _album: ItemId) -> Result<Option<f32>> {
        todo!()
    }

    /// Newest first.
    pub fn artist_albums(&self, _artist: ItemId) -> Result<Vec<Album>> {
        todo!()
    }

    pub fn playlist_entries(&self, _playlist: ItemId) -> Result<Vec<(PlaylistEntry, Track)>> {
        todo!()
    }

    // Search

    /// Matches every word against title, artist and album together, by prefix,
    /// ignoring case and accents: "bjork homog" finds Björk's Homogenic.
    pub fn search(&self, _text: &str, _limit: u32) -> Result<SearchResults> {
        todo!()
    }

    // Outbox

    pub fn outbox_push(&self, _payload: &serde_json::Value) -> Result<i64> {
        todo!()
    }

    /// Oldest first.
    pub fn outbox(&self, _limit: u32) -> Result<Vec<OutboxItem>> {
        todo!()
    }

    pub fn outbox_done(&self, _seq: i64) -> Result<()> {
        todo!()
    }

    pub fn outbox_failed(&self, _seq: i64) -> Result<()> {
        todo!()
    }
}
