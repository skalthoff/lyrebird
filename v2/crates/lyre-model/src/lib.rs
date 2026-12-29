//! The music types every other crate shares. No I/O, no behaviour beyond
//! parsing and formatting ids.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A Jellyfin item id: 16 bytes, written as 32 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(pub [u8; 16]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadItemId;

impl fmt::Display for BadItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a Jellyfin item id")
    }
}

impl std::error::Error for BadItemId {}

impl FromStr for ItemId {
    type Err = BadItemId;

    /// Accepts the plain and the dashed spelling, in either case.
    fn from_str(s: &str) -> Result<Self, BadItemId> {
        let mut out = [0u8; 16];
        let mut digits = 0;
        for b in s.bytes() {
            let value = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                b'-' => continue,
                _ => return Err(BadItemId),
            };
            if digits == 32 {
                return Err(BadItemId);
            }
            out[digits / 2] = out[digits / 2] << 4 | value;
            digits += 1;
        }
        if digits == 32 {
            Ok(Self(out))
        } else {
            Err(BadItemId)
        }
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for ItemId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ItemId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Codec {
    Flac,
    Alac,
    Pcm,
    Mp3,
    Aac,
    Opus,
    Vorbis,
    /// Anything the engine can't decode itself.
    Other,
}

impl Codec {
    pub fn is_lossless(self) -> bool {
        matches!(self, Self::Flac | Self::Alac | Self::Pcm)
    }
}

/// What the server says about a file. The decoder has the final word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub codec: Codec,
    /// File extension without the dot, as the server names it.
    pub container: String,
    pub sample_rate: u32,
    /// None for lossy codecs.
    pub bits: Option<u8>,
    pub channels: u8,
    pub bitrate: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ArtistRef {
    pub id: Option<ItemId>,
    pub name: String,
}

/// Per-user state, kept apart from the catalogue because it changes on its own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserData {
    pub favorite: bool,
    pub play_count: u32,
    /// Unix seconds.
    pub last_played: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: ItemId,
    pub title: String,
    pub album_id: Option<ItemId>,
    pub album: String,
    /// The track's own artists, not the album's.
    pub artists: Vec<ArtistRef>,
    pub album_artists: Vec<ArtistRef>,
    pub disc: Option<u32>,
    pub number: Option<u32>,
    pub year: Option<i32>,
    pub genres: Vec<String>,
    pub duration_ms: u64,
    /// None until the server has probed the file.
    pub format: Option<AudioFormat>,
    pub size: Option<u64>,
    /// dB to reach -18 LUFS. No peak comes with it, so a boost can clip.
    pub gain_db: Option<f32>,
    pub image_tag: Option<String>,
    pub has_lyrics: bool,
    /// Unix seconds.
    pub added_at: i64,
    pub user: UserData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub id: ItemId,
    pub title: String,
    pub artists: Vec<ArtistRef>,
    pub year: Option<i32>,
    pub genres: Vec<String>,
    pub gain_db: Option<f32>,
    pub image_tag: Option<String>,
    pub blurhash: Option<String>,
    pub added_at: i64,
    pub user: UserData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artist {
    pub id: ItemId,
    pub name: String,
    pub image_tag: Option<String>,
    pub blurhash: Option<String>,
    pub user: UserData,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: ItemId,
    pub name: String,
    pub image_tag: Option<String>,
    /// Unix seconds of the last change to its songs, when the server says.
    pub changed_at: Option<i64>,
}

/// One row of a playlist. The same track can appear twice, so edits go by
/// `entry_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub entry_id: String,
    pub track_id: ItemId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricLine {
    /// None when the lyrics aren't timed.
    pub start_ms: Option<u64>,
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_read_both_spellings_and_write_one() {
        let plain = "0123456789abcdef0123456789abcdef";
        let dashed = "01234567-89AB-CDEF-0123-456789ABCDEF";
        let id: ItemId = plain.parse().unwrap();
        assert_eq!(id, dashed.parse().unwrap());
        assert_eq!(id.to_string(), plain);
    }

    #[test]
    fn ids_refuse_other_lengths_and_letters() {
        for bad in [
            "",
            "0123",
            "0123456789abcdef0123456789abcdef0",
            "g123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(bad.parse::<ItemId>(), Err(BadItemId), "{bad:?}");
        }
    }
}
