//! The server's JSON, and how it becomes the types the rest of the app uses.

use std::borrow::Cow;
use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use lyre_model::{
    Album, Artist, ArtistRef, AudioFormat, Codec, ItemId, LyricLine, Playlist, PlaylistEntry,
    Track, UserData,
};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use crate::{Result, ServerError};

const TICKS_PER_MS: i64 = 10_000;

/// Items stay unparsed here, so that a bad one doesn't take the page with it.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Items<'a> {
    #[serde(borrow)]
    pub items: Vec<&'a RawValue>,
    #[serde(default)]
    pub total_record_count: u32,
}

impl<'a> Items<'a> {
    pub fn parse(body: &'a [u8]) -> Result<Self> {
        parse(body)
    }

    /// Leaves out what can't be read and what `convert` turns away.
    pub fn read<T>(&self, convert: impl Fn(Item) -> Option<T>) -> Vec<T> {
        let read = |raw: &&RawValue| match serde_json::from_str::<Item>(raw.get()) {
            Ok(item) => convert(item),
            Err(error) => {
                tracing::warn!(%error, "skipped an item that can't be read");
                None
            }
        };
        self.items.iter().filter_map(read).collect()
    }
}

/// Reads nothing but the ids: an item left out here would count as deleted.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Ids {
    pub items: Vec<Id>,
    pub total_record_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Id {
    #[serde(default, deserialize_with = "loose_id")]
    pub id: Option<ItemId>,
}

pub fn parse<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| ServerError::Malformed(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Item {
    id: ItemId,
    name: Option<String>,
    r#type: Option<String>,
    media_type: Option<String>,
    album: Option<String>,
    #[serde(default, deserialize_with = "loose_id")]
    album_id: Option<ItemId>,
    album_artist: Option<String>,
    album_artists: Option<Vec<NamedId>>,
    artists: Option<Vec<String>>,
    artist_items: Option<Vec<NamedId>>,
    index_number: Option<i64>,
    parent_index_number: Option<i64>,
    production_year: Option<i32>,
    genres: Option<Vec<String>>,
    run_time_ticks: Option<i64>,
    media_sources: Option<Vec<Source>>,
    normalization_gain: Option<f32>,
    has_lyrics: Option<bool>,
    image_tags: Option<HashMap<String, String>>,
    album_primary_image_tag: Option<String>,
    image_blur_hashes: Option<HashMap<String, HashMap<String, String>>>,
    date_created: Option<String>,
    date_last_media_added: Option<String>,
    user_data: Option<UserRow>,
    playlist_item_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NamedId {
    #[serde(default, deserialize_with = "loose_id")]
    id: Option<ItemId>,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Source {
    container: Option<String>,
    size: Option<i64>,
    bitrate: Option<i64>,
    media_streams: Option<Vec<Stream>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Stream {
    r#type: Option<String>,
    codec: Option<String>,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserRow {
    #[serde(default, deserialize_with = "loose_id")]
    pub item_id: Option<ItemId>,
    is_favorite: Option<bool>,
    play_count: Option<i64>,
    last_played_date: Option<String>,
}

impl From<UserRow> for UserData {
    fn from(row: UserRow) -> Self {
        Self {
            favorite: row.is_favorite.unwrap_or(false),
            play_count: narrow(row.play_count).unwrap_or(0),
            last_played: row.last_played_date.as_deref().and_then(unix_seconds),
        }
    }
}

impl Item {
    fn is(&self, wanted: &str) -> bool {
        self.r#type.as_deref().is_none_or(|t| t == wanted)
    }

    fn own_image(&self) -> Option<String> {
        self.image_tags.as_ref()?.get("Primary").cloned()
    }

    fn blurhash(&self) -> Option<String> {
        let hashes = self.image_blur_hashes.as_ref()?.get("Primary")?;
        hashes.get(&self.own_image()?).cloned()
    }

    fn added_at(&self) -> i64 {
        self.date_created
            .as_deref()
            .and_then(unix_seconds)
            .unwrap_or(0)
    }

    fn take_user(&mut self) -> UserData {
        self.user_data.take().map(Into::into).unwrap_or_default()
    }

    fn take_album_artists(&mut self) -> Vec<ArtistRef> {
        let named = self.album_artist.take().into_iter().collect();
        credits(self.album_artists.take(), Some(named))
    }

    pub fn track(mut self) -> Option<Track> {
        if !self.is("Audio") {
            return None;
        }
        let source = self.media_sources.take().and_then(|s| s.into_iter().next());
        // The album's picture, because servers seldom keep one per track. A
        // track's own is only used when there is no album to ask for one.
        let image_tag = match self.album_id {
            Some(_) => self.album_primary_image_tag.take(),
            None => self.own_image(),
        };
        Some(Track {
            id: self.id,
            album_id: self.album_id,
            album_artists: self.take_album_artists(),
            artists: credits(self.artist_items.take(), self.artists.take()),
            disc: narrow(self.parent_index_number),
            number: narrow(self.index_number),
            year: self.production_year,
            genres: genres(self.genres.take()),
            duration_ms: milliseconds(self.run_time_ticks),
            format: source.as_ref().and_then(Source::format),
            size: source.and_then(|s| u64::try_from(s.size?).ok()),
            gain_db: self.normalization_gain,
            image_tag,
            has_lyrics: self.has_lyrics.unwrap_or(false),
            added_at: self.added_at(),
            user: self.take_user(),
            title: self.name.unwrap_or_default(),
            album: self.album.unwrap_or_default(),
        })
    }

    pub fn album(mut self) -> Option<Album> {
        if !self.is("MusicAlbum") {
            return None;
        }
        let mut artists = self.take_album_artists();
        if artists.is_empty() {
            artists = credits(self.artist_items.take(), self.artists.take());
        }
        Some(Album {
            id: self.id,
            artists,
            year: self.production_year,
            genres: genres(self.genres.take()),
            gain_db: self.normalization_gain,
            image_tag: self.own_image(),
            blurhash: self.blurhash(),
            added_at: self.added_at(),
            user: self.take_user(),
            title: self.name.unwrap_or_default(),
        })
    }

    pub fn artist(mut self) -> Option<Artist> {
        Some(Artist {
            id: self.id,
            image_tag: self.own_image(),
            blurhash: self.blurhash(),
            user: self.take_user(),
            name: self.name.unwrap_or_default(),
        })
    }

    pub fn playlist(self) -> Option<Playlist> {
        if self.media_type.as_deref() == Some("Video") {
            return None;
        }
        Some(Playlist {
            id: self.id,
            image_tag: self.own_image(),
            changed_at: self.date_last_media_added.as_deref().and_then(unix_seconds),
            name: self.name.unwrap_or_default(),
        })
    }

    pub fn playlist_entry(self) -> Option<PlaylistEntry> {
        Some(PlaylistEntry {
            entry_id: self.playlist_item_id?,
            track_id: self.id,
        })
    }

    pub fn user(mut self) -> Option<(ItemId, UserData)> {
        Some((self.id, self.take_user()))
    }
}

impl Source {
    fn format(&self) -> Option<AudioFormat> {
        let stream = self
            .media_streams
            .as_ref()?
            .iter()
            .find(|s| s.r#type.as_deref() == Some("Audio"))?;
        let codec = codec(stream.codec.as_deref()?);
        Some(AudioFormat {
            codec,
            container: self.extension(),
            sample_rate: narrow(stream.sample_rate).filter(|&rate| rate > 0)?,
            bits: narrow(stream.bit_depth).filter(|&bits| bits > 0 && codec.is_lossless()),
            channels: narrow(stream.channels).filter(|&n| n > 0)?,
            // The stream's own bitrate is usually missing for FLAC.
            bitrate: narrow(self.bitrate),
        })
    }

    /// Some servers name every extension the format goes by.
    fn extension(&self) -> String {
        let names = self.container.as_deref().unwrap_or_default();
        let mut names = names.split(',').map(str::trim);
        let first = names.next().unwrap_or_default();
        names.find(|n| *n == "m4a").unwrap_or(first).to_lowercase()
    }
}

fn codec(name: &str) -> Codec {
    match name.to_ascii_lowercase().as_str() {
        "flac" => Codec::Flac,
        "alac" => Codec::Alac,
        "mp3" => Codec::Mp3,
        "aac" => Codec::Aac,
        "opus" => Codec::Opus,
        "vorbis" => Codec::Vorbis,
        name if name == "pcm" || name.starts_with("pcm_") => Codec::Pcm,
        _ => Codec::Other,
    }
}

/// Names alone serve when the server sent no ids.
fn credits(linked: Option<Vec<NamedId>>, names: Option<Vec<String>>) -> Vec<ArtistRef> {
    let linked: Vec<_> = linked
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some(ArtistRef {
                id: a.id,
                name: a.name?,
            })
        })
        .collect();
    if !linked.is_empty() {
        return linked;
    }
    let names = names.into_iter().flatten().filter(|n| !n.is_empty());
    names.map(|name| ArtistRef { id: None, name }).collect()
}

/// Many files carry all their genres in one tag, such as "Jazz;Blues".
fn genres(tags: Option<Vec<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags.iter().flatten() {
        for genre in tag.split(';').map(str::trim) {
            if !genre.is_empty() && !out.iter().any(|g| g == genre) {
                out.push(genre.into());
            }
        }
    }
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Lyrics {
    #[serde(default)]
    lyrics: Vec<Line>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Line {
    text: Option<String>,
    start: Option<i64>,
}

impl Lyrics {
    /// The server has already applied the file's own time offset.
    pub fn lines(self) -> Vec<LyricLine> {
        let line = |line: Line| LyricLine {
            start_ms: line.start.map(|ticks| milliseconds(Some(ticks))),
            text: line.text.unwrap_or_default(),
        };
        self.lyrics.into_iter().map(line).collect()
    }
}

fn milliseconds(ticks: Option<i64>) -> u64 {
    u64::try_from(ticks.unwrap_or(0) / TICKS_PER_MS).unwrap_or(0)
}

pub fn ticks(milliseconds: u64) -> i64 {
    i64::try_from(milliseconds)
        .unwrap_or(i64::MAX)
        .saturating_mul(TICKS_PER_MS)
}

fn narrow<T: TryFrom<i64>>(value: Option<i64>) -> Option<T> {
    T::try_from(value?).ok()
}

pub fn unix_seconds(text: &str) -> Option<i64> {
    // How servers write a date that was never set.
    if text.starts_with("0001-") {
        return None;
    }
    let time = text.parse::<Timestamp>().or_else(|_| {
        // Without an offset, dates are in UTC.
        TimeZone::UTC.to_timestamp(text.parse::<DateTime>()?)
    });
    time.ok().map(Timestamp::as_second)
}

/// An empty or odd id says nothing, but the rest of the item still counts.
fn loose_id<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<ItemId>, D::Error> {
    let text = Option::<Cow<'de, str>>::deserialize(d)?;
    Ok(text.and_then(|t| t.parse().ok()))
}
