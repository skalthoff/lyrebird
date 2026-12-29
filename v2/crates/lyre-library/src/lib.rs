//! The whole catalogue on disk. Every screen reads from here, never from the
//! network, so sorting, filtering, counts and search always cover the entire
//! library. One database file per server and user.
//!
//! Blocking: call it off the main thread. Reads run beside a write.

mod order;
mod read;
mod schema;
mod text;
mod write;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use lyre_model::{Album, Artist, AudioFormat, ItemId, Playlist, PlaylistEntry, Track, UserData};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::read::List;
use crate::write::{Row, Writer};

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("library database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("library file: {0}")]
    File(#[from] std::io::Error),
    /// Written by a newer version of the app.
    #[error("the library was written by a newer version of Lyrebird")]
    TooNew,
}

pub type Result<T> = std::result::Result<T, LibraryError>;

/// What a list is ordered by. Artists have no year or date of their own, so
/// for them those mean the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sort {
    /// Ignores a leading article, case and accents. Numbers go by their value,
    /// and names that don't start with a letter from A to Z come first.
    Name,
    /// Artist, then year, then album order. A track goes by the artist and the
    /// year of its album, which keeps the album whole.
    Artist,
    /// A row without a year counts as older than any other.
    Year,
    Added,
    PlayCount,
    /// Never played counts as longest ago.
    LastPlayed,
}

/// Shared by every windowed list. Every field left at its default lets
/// everything through.
///
/// An album has its own genres and year, and passes `lossless` and `hi_res`
/// when one of its tracks does. An artist passes genre, years and format when
/// a single track that credits them passes all of these. Playlists ignore the
/// filter.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub favorites: bool,
    /// Tracks that credit this artist, as their own or as their album's. For
    /// albums, only the album's own artists count.
    pub artist: Option<ItemId>,
    /// Ignores case and accents.
    pub genre: Option<String>,
    /// The first and the last year. A row without a year doesn't pass.
    pub years: Option<(i32, i32)>,
    pub lossless: bool,
    /// Above 48 kHz or above 16 bits.
    pub hi_res: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub sort: Sort,
    /// Turns the sort around, but not the tracks of an album that tie in it.
    pub descending: bool,
    pub filter: Filter,
}

/// A–Z rail: where each letter starts in a name-sorted list. '#' holds the
/// rest and comes first.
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

/// One bit for each combination of lossless and hi-res, so that an album or an
/// artist can hold the combinations of all their tracks.
#[derive(Clone, Copy)]
struct Quality(i64);

impl Quality {
    fn of(format: Option<&AudioFormat>) -> Self {
        let lossless = format.is_some_and(|f| f.codec.is_lossless());
        let hi_res = format.is_some_and(|f| f.sample_rate > 48_000 || f.bits > Some(16));
        Self(1 << (u8::from(lossless) + 2 * u8::from(hi_res)))
    }

    /// The combinations a filter lets through, or None when that is all.
    fn wanted(filter: &Filter) -> Option<Self> {
        match (filter.lossless, filter.hi_res) {
            (false, false) => None,
            (true, false) => Some(Self(0b1010)),
            (false, true) => Some(Self(0b1100)),
            (true, true) => Some(Self(0b1000)),
        }
    }
}

/// Idle read connections kept open.
const READERS: usize = 4;

pub struct Library {
    file: PathBuf,
    /// Closed before the writer: only the last connection to go clears away
    /// the write-ahead log, and a reader isn't allowed to.
    readers: Mutex<Vec<Connection>>,
    writer: Mutex<Connection>,
}

impl Library {
    /// Creates the file if there is none. A damaged file, or one from an older
    /// version, is moved aside and replaced by an empty library that keeps
    /// what could be read of the outbox. Everything else, the saved state
    /// included, is gone then, so the next sync starts from nothing.
    pub fn open(file: &Path) -> Result<Self> {
        Ok(Self {
            readers: Mutex::default(),
            writer: Mutex::new(schema::open(file)?),
            file: file.into(),
        })
    }

    fn read<T>(&self, call: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let idle = self.readers.lock().pop();
        let result = idle.map_or_else(|| schema::reader(&self.file), Ok);
        let result = result.and_then(|mut conn| {
            // One snapshot for all the queries of a call.
            let tx = conn.transaction()?;
            let value = call(&tx)?;
            tx.finish()?;
            Ok((conn, value))
        });
        let (conn, value) = result.map_err(|e| self.failed(e))?;
        let mut readers = self.readers.lock();
        if readers.len() < READERS {
            readers.push(conn);
        }
        Ok(value)
    }

    fn write<T>(&self, call: impl FnOnce(&mut Writer) -> rusqlite::Result<T>) -> Result<T> {
        let mut conn = self.writer.lock();
        let result = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .and_then(|tx| {
                let mut writer = Writer::new(tx);
                let value = call(&mut writer)?;
                writer.finish()?;
                Ok(value)
            });
        schema::trim_log(&conn, &self.file);
        result.map_err(|e| self.failed(e))
    }

    fn failed(&self, error: rusqlite::Error) -> LibraryError {
        if schema::is_damage(&error) {
            schema::mark_suspect(&self.file, &error);
        }
        error.into()
    }

    // Sync

    /// All or nothing. A row replaces the one before it, user data included:
    /// the newest write wins, so a caller with changes the server hasn't
    /// confirmed puts them into the rows first. Songs of a playlist stay.
    pub fn apply(&self, batch: &Batch) -> Result<Changed> {
        fn put<T: Row>(w: &mut Writer, rows: &[T]) -> rusqlite::Result<usize> {
            let mut changed = 0;
            for row in rows {
                changed += usize::from(w.put(row)?);
            }
            Ok(changed)
        }
        self.write(|w| {
            Ok(Changed {
                artists: put(w, &batch.artists)?,
                albums: put(w, &batch.albums)?,
                tracks: put(w, &batch.tracks)?,
                playlists: put(w, &batch.playlists)?,
            })
        })
    }

    /// Returns how many items changed. Ids that aren't in the library are
    /// skipped; their rows bring their own user data when they arrive.
    pub fn apply_user_data(&self, rows: &[(ItemId, UserData)]) -> Result<usize> {
        self.write(|w| {
            let mut changed = 0;
            for &(id, user) in rows {
                changed += usize::from(w.set_user_by_id(id, user)?);
            }
            Ok(changed)
        })
    }

    /// Replaces them all. Neither the playlist nor its tracks have to be in
    /// the library yet.
    pub fn set_playlist_entries(&self, playlist: ItemId, entries: &[PlaylistEntry]) -> Result<()> {
        self.write(|w| w.set_entries(playlist, entries))
    }

    /// Returns how many rows went. An album's tracks and a playlist's place
    /// for a track stay.
    pub fn remove(&self, ids: &[ItemId]) -> Result<usize> {
        self.write(|w| {
            let mut removed = 0;
            for &id in ids {
                for kind in schema::KINDS {
                    removed += usize::from(w.remove(kind, id)?);
                }
            }
            Ok(removed)
        })
    }

    /// Deletes every row of `kind` whose id is not in `present`: the only way
    /// to notice what was deleted while the app was closed. Unless it is
    /// `certain`, it refuses by returning Ok(None) when that would remove more
    /// than half of a library of over 100 rows, because then the listing is
    /// probably wrong.
    pub fn reconcile(
        &self,
        kind: Kind,
        present: &[ItemId],
        certain: bool,
    ) -> Result<Option<usize>> {
        let present: HashSet<ItemId> = present.iter().copied().collect();
        self.write(|w| {
            let mut total = 0;
            let mut gone = Vec::new();
            {
                let mut stmt = w.sql(&format!(
                    "SELECT i.id FROM {} t JOIN item i ON i.key = t.key",
                    kind.table()
                ))?;
                for id in stmt.query_map([], |r| r.get(0).map(ItemId))? {
                    let id = id?;
                    total += 1;
                    if !present.contains(&id) {
                        gone.push(id);
                    }
                }
            }
            if !certain && total > 100 && gone.len() * 2 > total {
                return Ok(None);
            }
            for &id in &gone {
                w.remove(kind, id)?;
            }
            Ok(Some(gone.len()))
        })
    }

    pub fn state(&self, key: &str) -> Result<Option<String>> {
        self.read(|conn| {
            conn.prepare_cached("SELECT value FROM state WHERE key = ?1")?
                .query_row([key], |r| r.get(0))
                .optional()
        })
    }

    pub fn set_state(&self, key: &str, value: &str) -> Result<()> {
        self.write(|w| {
            w.sql("INSERT OR REPLACE INTO state VALUES (?1, ?2)")?
                .execute([key, value])?;
            Ok(())
        })
    }

    // Lists

    /// As many as the list with the same filter has.
    pub fn count(&self, kind: Kind, filter: &Filter) -> Result<u64> {
        self.read(|conn| List::new(conn, kind, &by_name(filter))?.count())
    }

    pub fn tracks(&self, query: &Query, offset: u64, limit: u32) -> Result<Vec<Track>> {
        self.list(query, offset, limit)
    }

    pub fn albums(&self, query: &Query, offset: u64, limit: u32) -> Result<Vec<Album>> {
        self.list(query, offset, limit)
    }

    pub fn artists(&self, query: &Query, offset: u64, limit: u32) -> Result<Vec<Artist>> {
        self.list(query, offset, limit)
    }

    fn list<T: Row>(&self, query: &Query, offset: u64, limit: u32) -> Result<Vec<T>> {
        self.read(|conn| {
            let keys = List::new(conn, T::KIND, query)?.page(offset, Some(limit))?;
            read::rows(conn, keys)
        })
    }

    /// All of them, by name.
    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        self.list(&by_name(&Filter::default()), 0, u32::MAX)
    }

    /// Letters that no name starts with are left out.
    pub fn sections(&self, kind: Kind, filter: &Filter) -> Result<Vec<Section>> {
        self.read(|conn| List::new(conn, kind, &by_name(filter))?.sections())
    }

    /// Every id the query matches, in order: what "play all" and "shuffle"
    /// queue, however large the list is.
    pub fn track_ids(&self, query: &Query) -> Result<Vec<ItemId>> {
        self.read(|conn| {
            let keys = List::new(conn, Kind::Track, query)?.page(0, None)?;
            let mut stmt = conn.prepare_cached("SELECT id FROM item WHERE key = ?1")?;
            keys.into_iter()
                .map(|key| stmt.query_row([key], |r| r.get(0).map(ItemId)))
                .collect()
        })
    }

    /// Every genre that has tracks, by name, with the number of them.
    pub fn genres(&self) -> Result<Vec<(String, u64)>> {
        let mut genres: Vec<(String, u64)> = self.read(|conn| {
            conn.prepare_cached(
                "SELECT g.name, l.tracks
                 FROM (SELECT genre, count(*) AS tracks FROM track_genre GROUP BY genre) l
                 JOIN genre g ON g.key = l.genre",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.unsigned_abs())))?
            .collect()
        })?;
        genres.sort_by_cached_key(|(name, _)| text::sort_key(name));
        Ok(genres)
    }

    // Single items

    pub fn track(&self, id: ItemId) -> Result<Option<Track>> {
        self.one(id)
    }

    fn one<T: Row>(&self, id: ItemId) -> Result<Option<T>> {
        self.read(|conn| {
            let key = read::key(conn, T::KIND, id)?;
            Ok(read::rows(conn, key)?.pop())
        })
    }

    /// In the order asked for; ids that aren't in the library are left out.
    pub fn tracks_by_id(&self, ids: &[ItemId]) -> Result<Vec<Track>> {
        self.read(|conn| {
            let keys = ids.iter().map(|&id| read::key(conn, Kind::Track, id));
            let keys = keys.collect::<rusqlite::Result<Vec<_>>>()?;
            read::rows(conn, keys.into_iter().flatten())
        })
    }

    pub fn album(&self, id: ItemId) -> Result<Option<Album>> {
        self.one(id)
    }

    pub fn artist(&self, id: ItemId) -> Result<Option<Artist>> {
        self.one(id)
    }

    /// By disc, then number, then title.
    pub fn album_tracks(&self, album: ItemId) -> Result<Vec<Track>> {
        let mut tracks: Vec<Track> = self.read(|conn| {
            let Some(album) = read::key(conn, Kind::Album, album)? else {
                return Ok(Vec::new());
            };
            let (first, last) = write::places(album);
            let keys = conn
                .prepare_cached("SELECT key FROM track WHERE place BETWEEN ?1 AND ?2")?
                .query_map([first, last], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            read::rows(conn, keys)
        })?;
        tracks.sort_by_cached_key(|t| {
            let number = t.number.unwrap_or(u32::MAX);
            (t.disc.unwrap_or(1), number, text::sort_key(&t.title))
        });
        Ok(tracks)
    }

    /// The album's own gain, or the duration-weighted mean energy of its
    /// tracks' gains when the server has none.
    pub fn album_gain_db(&self, album: ItemId) -> Result<Option<f32>> {
        if let Some(gain) = self.album(album)?.and_then(|a| a.gain_db) {
            return Ok(Some(gain));
        }
        let mut energy = 0.0;
        let mut total = 0.0;
        for track in self.album_tracks(album)? {
            if let Some(gain) = track.gain_db {
                // A track that needs less gain is louder.
                let duration = track.duration_ms.max(1) as f64;
                energy += duration * 10f64.powf(f64::from(-gain) / 10.0);
                total += duration;
            }
        }
        Ok((total > 0.0).then(|| (-10.0 * (energy / total).log10()) as f32))
    }

    /// Newest first.
    pub fn artist_albums(&self, artist: ItemId) -> Result<Vec<Album>> {
        let query = Query {
            sort: Sort::Year,
            descending: true,
            filter: Filter {
                artist: Some(artist),
                ..Filter::default()
            },
        };
        self.list(&query, 0, u32::MAX)
    }

    /// In playlist order. Entries whose track isn't in the library are left
    /// out.
    pub fn playlist_entries(&self, playlist: ItemId) -> Result<Vec<(PlaylistEntry, Track)>> {
        self.read(|conn| {
            let Some(playlist) = read::key(conn, Kind::Playlist, playlist)? else {
                return Ok(Vec::new());
            };
            let entries = conn
                .prepare_cached(
                    "SELECT e.track, e.entry_id FROM playlist_entry e
                     JOIN track t ON t.key = e.track WHERE e.playlist = ?1 ORDER BY e.position",
                )?
                .query_map([playlist], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
            let tracks: Vec<Track> = read::rows(conn, entries.iter().map(|e| e.0))?;
            let entries = entries.into_iter().zip(tracks);
            Ok(entries
                .map(|((_, entry_id), track)| {
                    let track_id = track.id;
                    (PlaylistEntry { entry_id, track_id }, track)
                })
                .collect())
        })
    }

    // Search

    /// Matches every word against title, artist and album together, by prefix,
    /// ignoring case, accents and punctuation: "bjork homog" finds Björk's
    /// Homogenic, and "acdc" finds AC/DC. At most `limit` of each kind, best
    /// first: the exact name, with or without an article, then names that start
    /// with the text, then the rest, each by plays and favourites.
    pub fn search(&self, text: &str, limit: u32) -> Result<SearchResults> {
        fn find<T: Row>(conn: &Connection, text: &str, limit: u32) -> rusqlite::Result<Vec<T>> {
            read::rows(conn, read::search(conn, T::KIND, text, limit)?)
        }
        self.read(|conn| {
            Ok(SearchResults {
                tracks: find(conn, text, limit)?,
                albums: find(conn, text, limit)?,
                artists: find(conn, text, limit)?,
                playlists: find(conn, text, limit)?,
            })
        })
    }

    // Outbox

    pub fn outbox_push(&self, payload: &serde_json::Value) -> Result<i64> {
        self.write(|w| {
            w.sql("INSERT INTO outbox(payload) VALUES (?1)")?
                .insert([payload.to_string()])
        })
    }

    /// Oldest first.
    pub fn outbox(&self, limit: u32) -> Result<Vec<OutboxItem>> {
        self.read(|conn| {
            conn.prepare_cached(&format!("{} ORDER BY seq LIMIT ?1", schema::OUTBOX))?
                .query_map([limit], schema::outbox_item)?
                .collect()
        })
    }

    pub fn outbox_done(&self, seq: i64) -> Result<()> {
        self.write(|w| {
            w.sql("DELETE FROM outbox WHERE seq = ?1")?.execute([seq])?;
            Ok(())
        })
    }

    pub fn outbox_failed(&self, seq: i64) -> Result<()> {
        self.write(|w| {
            w.sql("UPDATE outbox SET attempts = attempts + 1 WHERE seq = ?1")?
                .execute([seq])?;
            Ok(())
        })
    }
}

fn by_name(filter: &Filter) -> Query {
    Query {
        sort: Sort::Name,
        descending: false,
        filter: filter.clone(),
    }
}
