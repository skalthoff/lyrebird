//! The Jellyfin REST calls Lyrebird makes.

use std::collections::HashMap;

use lyre_model::{Album, Artist, ItemId, LyricLine, Playlist, PlaylistEntry, Track, UserData};

use crate::Result;

/// How this installation introduces itself. The device id must stay the same
/// for the life of the installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub device_id: String,
    pub device_name: String,
    pub version: String,
}

/// What a sign-in returns and the app keeps. The token belongs in the
/// Keychain, and `Debug` must never print it.
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub server_url: String,
    pub server_id: String,
    pub user_id: ItemId,
    pub user_name: String,
    pub token: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("server_url", &self.server_url)
            .field("user_name", &self.user_name)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Page {
    pub start: u32,
    pub limit: u32,
    /// Only items saved since this moment, in unix seconds.
    pub changed_since: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemPage<T> {
    pub items: Vec<T>,
    /// Rows the server returned, including any that were skipped because they
    /// couldn't be read. Page by this, not by `items.len()`.
    pub returned: u32,
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackReport {
    pub track: ItemId,
    /// A new one for every listen.
    pub play_session: String,
    pub position_ms: u64,
    pub paused: bool,
}

/// A whole listen that happened without a connection.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ListenReport {
    pub track: ItemId,
    pub play_session: String,
    /// Unix milliseconds.
    pub started_at: i64,
    pub stopped_at: i64,
    pub position_ms: u64,
    pub listened_ms: u64,
}

/// Cheap to clone; clones share connections.
#[derive(Clone)]
pub struct Client {}

impl Client {
    /// Accepts a bare host name, and tries https before http. An address the
    /// user typed with a scheme is used as typed.
    pub async fn discover(
        _address: &str,
        _credentials: &Credentials,
    ) -> Result<(String, ServerInfo)> {
        todo!()
    }

    pub async fn sign_in(
        _server_url: &str,
        _user: &str,
        _password: &str,
        _credentials: &Credentials,
    ) -> Result<Account> {
        todo!()
    }

    pub fn new(_account: Account, _credentials: Credentials) -> Result<Self> {
        todo!()
    }

    pub fn account(&self) -> &Account {
        todo!()
    }

    pub async fn sign_out(&self) -> Result<()> {
        todo!()
    }

    /// Unix seconds from the server's own `Date` header, for sync checkpoints.
    pub async fn server_time(&self) -> Result<i64> {
        todo!()
    }

    pub async fn tracks(&self, _page: Page) -> Result<ItemPage<Track>> {
        todo!()
    }

    pub async fn albums(&self, _page: Page) -> Result<ItemPage<Album>> {
        todo!()
    }

    /// Album artists and track artists alike.
    pub async fn artists(&self, _page: Page) -> Result<ItemPage<Artist>> {
        todo!()
    }

    pub async fn playlists(&self) -> Result<Vec<Playlist>> {
        todo!()
    }

    pub async fn playlist_entries(&self, _playlist: ItemId) -> Result<Vec<PlaylistEntry>> {
        todo!()
    }

    /// Every id of an item type ("Audio", "MusicAlbum"), for finding
    /// deletions.
    pub async fn ids(&self, _item_type: &str) -> Result<Vec<ItemId>> {
        todo!()
    }

    /// Favourites, plays and ratings changed since then, in unix seconds.
    pub async fn user_data_since(&self, _since: i64) -> Result<Vec<(ItemId, UserData)>> {
        todo!()
    }

    pub async fn set_favorite(&self, _item: ItemId, _favorite: bool) -> Result<UserData> {
        todo!()
    }

    pub async fn instant_mix(&self, _seed: ItemId, _limit: u32) -> Result<Vec<Track>> {
        todo!()
    }

    pub async fn similar_albums(&self, _album: ItemId, _limit: u32) -> Result<Vec<Album>> {
        todo!()
    }

    /// None when there are none.
    pub async fn lyrics(&self, _track: ItemId) -> Result<Option<Vec<LyricLine>>> {
        todo!()
    }

    pub async fn report_started(&self, _report: &PlaybackReport) -> Result<()> {
        todo!()
    }

    pub async fn report_progress(&self, _report: &PlaybackReport) -> Result<()> {
        todo!()
    }

    pub async fn report_stopped(&self, _report: &PlaybackReport) -> Result<()> {
        todo!()
    }

    /// `NotFound` when the server doesn't offer it.
    pub async fn report_listen(&self, _listen: &ListenReport) -> Result<()> {
        todo!()
    }

    /// Needs no token, so it is safe to hand to an image loader. `pixels` is
    /// the longer side.
    pub fn image_url(&self, _item: ItemId, _tag: &str, _pixels: u32) -> String {
        todo!()
    }

    /// The original file. The token is not in the URL; send
    /// `authorization_headers` with it.
    pub fn stream_url(&self, _track: ItemId) -> String {
        todo!()
    }

    pub fn authorization_headers(&self) -> HashMap<String, String> {
        todo!()
    }
}
