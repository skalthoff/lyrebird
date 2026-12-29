//! The Jellyfin REST calls Lyrebird makes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use lyre_model::{Album, Artist, ItemId, LyricLine, Playlist, PlaylistEntry, Track, UserData};
use reqwest::header::{self, HeaderValue};
use reqwest::{Method, RequestBuilder, Response, Url};
use serde::Deserialize;
use serde_json::json;

use crate::dto::{self, Item, Items};
use crate::http::{self, Pace};
use crate::{Result, ServerError};

/// Everything `Track` and `Album` need that lists leave out by default.
const FIELDS: &str = "MediaSources,Genres,DateCreated";
const INFO: &str = "System/Info/Public";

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
pub struct Client {
    inner: Arc<Inner>,
}

struct Inner {
    http: reqwest::Client,
    base: Url,
    account: Account,
    authorization: HeaderValue,
    pace: Pace,
}

impl Client {
    /// Accepts a bare host name, and tries https before http. An address the
    /// user typed with a scheme is used as typed, unless that host itself
    /// sends http on to https.
    pub async fn discover(
        address: &str,
        credentials: &Credentials,
    ) -> Result<(String, ServerInfo)> {
        let address = address.trim();
        if address.contains("://") {
            return public_info(&base_url(address)?, credentials).await;
        }
        let secure = base_url(&format!("https://{address}"))?;
        let plain = base_url(&format!("http://{address}"))?;
        match public_info(&secure, credentials).await {
            Ok(found) => Ok(found),
            Err(secure_error) => public_info(&plain, credentials)
                .await
                .map_err(|plain_error| match secure_error {
                    ServerError::Unreachable(_) => plain_error,
                    other => other,
                }),
        }
    }

    pub async fn sign_in(
        server_url: &str,
        user: &str,
        password: &str,
        credentials: &Credentials,
    ) -> Result<Account> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct SignIn {
            user: User,
            access_token: String,
            server_id: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct User {
            id: ItemId,
            name: String,
        }

        let base = base_url(server_url)?;
        let response = anonymous(credentials)?
            .post(join(&base, "Users/AuthenticateByName"))
            .header(header::AUTHORIZATION, authorization(credentials, None)?)
            .json(&json!({ "Username": user, "Pw": password }))
            .send()
            .await
            .map_err(http::unreachable)?;
        let response = match http::check(response, "").await {
            Err(ServerError::Unauthorized) => return Err(ServerError::BadCredentials),
            other => other?,
        };
        let body = response.bytes().await.map_err(http::unreachable)?;
        // A parser's own message could quote the token.
        let answer: SignIn = serde_json::from_slice(&body)
            .map_err(|_| ServerError::Malformed("the sign-in answer is incomplete".into()))?;
        Ok(Account {
            server_url: text(&base),
            server_id: answer.server_id,
            user_id: answer.user.id,
            user_name: answer.user.name,
            token: answer.access_token,
        })
    }

    pub fn new(account: Account, credentials: Credentials) -> Result<Self> {
        Self::with_pace(account, &credentials, Pace::default())
    }

    pub(crate) fn with_pace(
        account: Account,
        credentials: &Credentials,
        pace: Pace,
    ) -> Result<Self> {
        let http = http::builder(&pace)
            .read_timeout(pace.stall)
            .user_agent(user_agent(credentials))
            .build()
            .map_err(http::unreachable)?;
        Ok(Self {
            inner: Arc::new(Inner {
                http,
                base: base_url(&account.server_url)?,
                authorization: authorization(credentials, Some(&account.token))?,
                account,
                pace,
            }),
        })
    }

    pub fn account(&self) -> &Account {
        &self.inner.account
    }

    pub async fn sign_out(&self) -> Result<()> {
        match self.post("Sessions/Logout", None).await {
            // The token had already ended.
            Ok(_) | Err(ServerError::Unauthorized) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Whether the server itself answers at its address, and not a hotspot's
    /// sign-in page or a proxy that has lost it.
    pub async fn is_there(&self) -> bool {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Info {
            id: String,
        }
        let Ok(body) = self.get(self.url(INFO)).await else {
            return false;
        };
        serde_json::from_slice::<Info>(&body)
            .is_ok_and(|info| info.id == self.inner.account.server_id)
    }

    /// Unix seconds from the server's own `Date` header, for sync checkpoints.
    pub async fn server_time(&self) -> Result<i64> {
        let url = self.url(INFO);
        let response = http::retrying(self.inner.pace.backoff, || self.fetch(url.clone())).await?;
        response
            .headers()
            .get(header::DATE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| jiff::fmt::rfc2822::parse(v).ok())
            .map(|time| time.timestamp().as_second())
            .ok_or_else(|| ServerError::Malformed("it doesn't say what time it is".into()))
    }

    pub async fn tracks(&self, page: Page) -> Result<ItemPage<Track>> {
        self.page("Audio", page, Item::track).await
    }

    pub async fn albums(&self, page: Page) -> Result<ItemPage<Album>> {
        self.page("MusicAlbum", page, Item::album).await
    }

    /// Album artists and track artists alike.
    pub async fn artists(&self, page: Page) -> Result<ItemPage<Artist>> {
        // The server's /Artists lists leave out one kind or the other and
        // can't be limited to what changed.
        self.page("MusicArtist", page, Item::artist).await
    }

    pub async fn playlists(&self) -> Result<Vec<Playlist>> {
        let mut url = self.items("Playlist");
        url.query_pairs_mut()
            .append_pair("Fields", "DateLastMediaAdded")
            .append_pair("EnableUserData", "false");
        let body = self.get(url).await?;
        Ok(Items::parse(&body)?.read(Item::playlist))
    }

    pub async fn playlist_entries(&self, playlist: ItemId) -> Result<Vec<PlaylistEntry>> {
        let mut url = self.as_user(&format!("Playlists/{playlist}/Items"));
        url.query_pairs_mut()
            .append_pair("EnableUserData", "false")
            .append_pair("EnableImages", "false");
        let body = self.get(url).await?;
        Ok(Items::parse(&body)?.read(Item::playlist_entry))
    }

    /// Every id of an item type ("Audio", "MusicAlbum"), for finding
    /// deletions. Fails rather than return an incomplete list.
    pub async fn ids(&self, item_type: &str) -> Result<Vec<ItemId>> {
        for _ in 0..3 {
            if let Some(ids) = self.try_ids(item_type).await? {
                return Ok(ids);
            }
            tracing::debug!(item_type, "the list changed while it was read");
        }
        Err(ServerError::Malformed(
            "the list kept changing while it was read".into(),
        ))
    }

    /// None when rows moved between pages, because one may then be missing.
    async fn try_ids(&self, item_type: &str) -> Result<Option<Vec<ItemId>>> {
        const LIMIT: u32 = 10_000;
        let mut ids: Vec<Option<ItemId>> = Vec::new();
        loop {
            // Each page starts with the last row of the one before. If another
            // row is there now, some have moved.
            let known = ids.pop();
            let mut url = self.items(item_type);
            url.query_pairs_mut()
                .append_pair("StartIndex", &ids.len().to_string())
                .append_pair("Limit", &LIMIT.to_string())
                .append_pair("EnableUserData", "false")
                .append_pair("EnableImages", "false");
            let body = self.get(url).await?;
            let page: dto::Ids = dto::parse(&body)?;
            if known.is_some() && page.items.first().map(|row| row.id) != known {
                return Ok(None);
            }
            ids.extend(page.items.iter().map(|row| row.id));
            if ids.len() == page.total_record_count as usize {
                return Ok(Some(ids.into_iter().flatten().collect()));
            }
            if page.items.len() <= usize::from(known.is_some()) {
                return Ok(None);
            }
        }
    }

    /// Favourites, plays and ratings changed since then, in unix seconds.
    pub async fn user_data_since(&self, since: i64) -> Result<Vec<(ItemId, UserData)>> {
        const LIMIT: u32 = 1000;
        let mut rows = Vec::new();
        let mut start = 0;
        loop {
            let mut url = self.items("Audio,MusicAlbum,MusicArtist,Playlist");
            url.query_pairs_mut()
                .append_pair("StartIndex", &start.to_string())
                .append_pair("Limit", &LIMIT.to_string())
                .append_pair("MinDateLastSavedForUser", &iso_seconds(since)?)
                .append_pair("EnableImages", "false");
            let body = self.get(url).await?;
            let page = Items::parse(&body)?;
            let returned = count(page.items.len());
            start += returned;
            rows.extend(page.read(Item::user));
            if returned == 0 || start >= page.total_record_count {
                return Ok(rows);
            }
        }
    }

    pub async fn set_favorite(&self, item: ItemId, favorite: bool) -> Result<UserData> {
        let url = self.as_user(&format!("UserFavoriteItems/{item}"));
        let method = if favorite {
            Method::POST
        } else {
            Method::DELETE
        };
        let body = self.send_once(self.request(method, url)).await?;
        Ok(dto::parse::<dto::UserRow>(&body)?.into())
    }

    pub async fn instant_mix(&self, seed: ItemId, limit: u32) -> Result<Vec<Track>> {
        let url = self.related(seed, "InstantMix", limit);
        let body = self.get(url).await?;
        Ok(Items::parse(&body)?.read(Item::track))
    }

    pub async fn similar_albums(&self, album: ItemId, limit: u32) -> Result<Vec<Album>> {
        let url = self.related(album, "Similar", limit);
        let body = self.get(url).await?;
        Ok(Items::parse(&body)?.read(Item::album))
    }

    /// None when there are none. Waits a few seconds when the server says it
    /// is still looking for them.
    pub async fn lyrics(&self, track: ItemId) -> Result<Option<Vec<LyricLine>>> {
        const LONGEST: Duration = Duration::from_secs(10);
        let url = self.url(&format!("Audio/{track}/Lyrics"));
        for tries_left in [2, 1, 0] {
            let found = http::retrying(self.inner.pace.backoff, || async {
                let response = self.request(Method::GET, url.clone()).send();
                let response = response.await.map_err(http::unreachable)?;
                let wait = retry_after(&response);
                match http::check(response, self.token()).await {
                    Err(ServerError::NotFound) => Ok(Err(wait)),
                    Err(error) => Err(error),
                    Ok(response) => Ok(Ok(response.bytes().await.map_err(http::unreachable)?)),
                }
            });
            match found.await? {
                Ok(body) => {
                    let lines = dto::parse::<dto::Lyrics>(&body)?.lines();
                    return Ok((!lines.is_empty()).then_some(lines));
                }
                Err(Some(wait)) if tries_left > 0 && wait <= LONGEST => {
                    tokio::time::sleep(wait).await;
                }
                Err(_) => break,
            }
        }
        Ok(None)
    }

    pub async fn report_started(&self, report: &PlaybackReport) -> Result<()> {
        self.report("Sessions/Playing", report).await
    }

    pub async fn report_progress(&self, report: &PlaybackReport) -> Result<()> {
        self.report("Sessions/Playing/Progress", report).await
    }

    pub async fn report_stopped(&self, report: &PlaybackReport) -> Result<()> {
        self.report("Sessions/Playing/Stopped", report).await
    }

    async fn report(&self, path: &str, report: &PlaybackReport) -> Result<()> {
        let body = json!({
            "ItemId": report.track,
            "MediaSourceId": report.track,
            "PlaySessionId": report.play_session,
            "PositionTicks": dto::ticks(report.position_ms),
            "IsPaused": report.paused,
            "CanSeek": true,
            "PlayMethod": "DirectPlay",
        });
        self.post(path, Some(body)).await.map(drop)
    }

    /// `NotFound` when the server doesn't offer it.
    pub async fn report_listen(&self, listen: &ListenReport) -> Result<()> {
        let body = json!({
            "ItemId": listen.track,
            "PlaySessionId": listen.play_session,
            "StartedAt": iso_milliseconds(listen.started_at)?,
            "StoppedAt": iso_milliseconds(listen.stopped_at)?,
            "PositionTicks": dto::ticks(listen.position_ms),
            "ListenedTicks": dto::ticks(listen.listened_ms),
        });
        self.post("Sessions/Playing/Offline", Some(body))
            .await
            .map(drop)
    }

    /// Needs no token, so it is safe to hand to an image loader. `pixels` is
    /// the longer side.
    pub fn image_url(&self, item: ItemId, tag: &str, pixels: u32) -> String {
        let mut url = self.url(&format!("Items/{item}/Images/Primary"));
        url.query_pairs_mut()
            .append_pair("tag", tag)
            .append_pair("maxWidth", &pixels.to_string())
            .append_pair("maxHeight", &pixels.to_string())
            .append_pair("quality", "90");
        url.into()
    }

    /// `Track::image_tag` belongs to the album's picture when the track has an
    /// album, and to the track's own when it has none.
    pub fn track_image_url(&self, track: &Track, pixels: u32) -> Option<String> {
        let item = track.album_id.unwrap_or(track.id);
        Some(self.image_url(item, track.image_tag.as_deref()?, pixels))
    }

    /// The original file. The token is not in the URL; send
    /// `authorization_headers` with it.
    pub fn stream_url(&self, track: ItemId) -> String {
        self.audio_url(track).into()
    }

    pub fn authorization_headers(&self) -> HashMap<String, String> {
        let value = self.inner.authorization.to_str().unwrap_or_default();
        HashMap::from([(header::AUTHORIZATION.to_string(), value.to_owned())])
    }

    pub(crate) fn pace(&self) -> &Pace {
        &self.inner.pace
    }

    pub(crate) fn token(&self) -> &str {
        &self.inner.account.token
    }

    pub(crate) fn authorization(&self) -> HeaderValue {
        self.inner.authorization.clone()
    }

    pub(crate) fn audio_url(&self, track: ItemId) -> Url {
        let mut url = self.url(&format!("Audio/{track}/stream"));
        url.set_query(Some("static=true"));
        url
    }

    pub(crate) fn url(&self, path: &str) -> Url {
        join(&self.inner.base, path)
    }

    pub(crate) fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.inner
            .http
            .request(method, url)
            .header(header::AUTHORIZATION, self.authorization())
    }

    async fn page<T>(
        &self,
        item_type: &str,
        page: Page,
        convert: fn(Item) -> Option<T>,
    ) -> Result<ItemPage<T>> {
        let mut url = self.items(item_type);
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("StartIndex", &page.start.to_string())
                .append_pair("Limit", &page.limit.to_string())
                .append_pair("Fields", FIELDS)
                .append_pair("EnableImageTypes", "Primary");
            if let Some(since) = page.changed_since {
                query.append_pair("MinDateLastSaved", &iso_seconds(since)?);
            }
        }
        let body = self.get(url).await?;
        let list = Items::parse(&body)?;
        Ok(ItemPage {
            items: list.read(convert),
            returned: count(list.items.len()),
            total: list.total_record_count,
        })
    }

    /// All items of a type in an order that stays put while it is paged.
    fn items(&self, item_type: &str) -> Url {
        let mut url = self.as_user("Items");
        url.query_pairs_mut()
            .append_pair("IncludeItemTypes", item_type)
            .append_pair("Recursive", "true")
            .append_pair("SortBy", "DateCreated,SortName");
        url
    }

    fn related(&self, item: ItemId, what: &str, limit: u32) -> Url {
        let mut url = self.as_user(&format!("Items/{item}/{what}"));
        url.query_pairs_mut()
            .append_pair("Limit", &limit.to_string())
            .append_pair("Fields", FIELDS)
            .append_pair("EnableImageTypes", "Primary");
        url
    }

    fn as_user(&self, path: &str) -> Url {
        let mut url = self.url(path);
        url.query_pairs_mut()
            .append_pair("UserId", &self.inner.account.user_id.to_string());
        url
    }

    async fn fetch(&self, url: Url) -> Result<Response> {
        let response = self.request(Method::GET, url).send().await;
        http::check(response.map_err(http::unreachable)?, self.token()).await
    }

    async fn get(&self, url: Url) -> Result<Vec<u8>> {
        http::retrying(self.inner.pace.backoff, || async {
            let response = self.fetch(url.clone()).await?;
            let body = response.bytes().await.map_err(http::unreachable)?;
            Ok(body.into())
        })
        .await
    }

    async fn post(&self, path: &str, body: Option<serde_json::Value>) -> Result<Vec<u8>> {
        let mut request = self.request(Method::POST, self.url(path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        self.send_once(request).await
    }

    /// Changes are never repeated: the first try may have arrived.
    async fn send_once(&self, request: RequestBuilder) -> Result<Vec<u8>> {
        let response = request.send().await.map_err(http::unreachable)?;
        let response = http::check(response, self.token()).await?;
        if http::is_web_page(&response) {
            let what = "a web page answered in its place";
            return Err(ServerError::Unreachable(what.into()));
        }
        let body = response.bytes().await.map_err(http::unreachable)?;
        Ok(body.into())
    }
}

/// For the calls made before there is a token.
fn anonymous(credentials: &Credentials) -> Result<reqwest::Client> {
    let pace = Pace::default();
    http::builder(&pace)
        .read_timeout(pace.stall)
        .redirect(http::same_host())
        .user_agent(user_agent(credentials))
        .build()
        .map_err(http::unreachable)
}

async fn public_info(base: &Url, credentials: &Credentials) -> Result<(String, ServerInfo)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Info {
        id: String,
        server_name: String,
        version: String,
    }

    let not_a_server = || ServerError::Malformed("no Jellyfin server answers there".into());
    let response = anonymous(credentials)?
        .get(join(base, INFO))
        .send()
        .await
        .map_err(http::unreachable)?;
    let mut found = response.url().clone();
    let response = match http::check(response, "").await {
        Err(ServerError::NotFound) => return Err(not_a_server()),
        other => other?,
    };
    let body = response.bytes().await.map_err(http::unreachable)?;
    let info: Info = serde_json::from_slice(&body).map_err(|_| not_a_server())?;
    let path = found.path().trim_end_matches(INFO).to_owned();
    found.set_path(&path);
    let info = ServerInfo {
        id: info.id,
        name: info.server_name,
        version: info.version,
    };
    Ok((text(&found), info))
}

/// Keeps a path, because servers can live below one.
fn base_url(address: &str) -> Result<Url> {
    let bad = |why: &str| ServerError::BadAddress(why.into());
    let mut url = Url::parse(address).map_err(|e| bad(&e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad("it has to start with https:// or http://"));
    }
    // It would travel in the Authorization header, in place of the token.
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("it can't contain a user name"));
    }
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Ok(url)
}

fn join(base: &Url, path: &str) -> Url {
    let mut url = base.clone();
    url.set_path(&format!("{}/{path}", base.path().trim_end_matches('/')));
    url
}

fn text(base: &Url) -> String {
    base.as_str().trim_end_matches('/').to_owned()
}

fn user_agent(credentials: &Credentials) -> HeaderValue {
    HeaderValue::from_str(&format!("Lyrebird/{}", credentials.version))
        .unwrap_or(HeaderValue::from_static("Lyrebird"))
}

fn authorization(credentials: &Credentials, token: Option<&str>) -> Result<HeaderValue> {
    let mut value = format!(
        r#"MediaBrowser Client="Lyrebird", Device="{}", DeviceId="{}", Version="{}""#,
        percent(&credentials.device_name),
        percent(&credentials.device_id),
        percent(&credentials.version),
    );
    if let Some(token) = token {
        value.push_str(&format!(r#", Token="{}""#, percent(token)));
    }
    let mut value = HeaderValue::from_str(&value)
        .map_err(|_| ServerError::Malformed("the sign-in can't be sent".into()))?;
    value.set_sensitive(true);
    Ok(value)
}

/// Servers decode each value. Names of computers contain quotes, spaces and
/// letters that a header can't carry.
fn percent(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn retry_after(response: &Response) -> Option<Duration> {
    let value = response.headers().get(header::RETRY_AFTER)?;
    value.to_str().ok()?.parse().ok().map(Duration::from_secs)
}

fn count(rows: usize) -> u32 {
    u32::try_from(rows).unwrap_or(u32::MAX)
}

fn iso_seconds(unix: i64) -> Result<String> {
    iso(Timestamp::from_second(unix))
}

fn iso_milliseconds(unix: i64) -> Result<String> {
    iso(Timestamp::from_millisecond(unix))
}

fn iso(time: std::result::Result<Timestamp, jiff::Error>) -> Result<String> {
    time.map(|t| t.to_string())
        .map_err(|_| ServerError::Malformed("a date is out of range".into()))
}
