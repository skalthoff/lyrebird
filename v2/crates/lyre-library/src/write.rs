//! Taking in rows, and keeping every table derived from them in step.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::iter;

use lyre_model::{Album, Artist, ArtistRef, ItemId, Playlist, PlaylistEntry, Track, UserData};
use rusqlite::{CachedStatement, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::schema::NO_YEAR;
use crate::text::{fold, match_name, search_terms, sort_key};
use crate::{Kind, Quality};

type Result<T> = rusqlite::Result<T>;

/// The model type of one kind of row.
pub(crate) trait Row: Clone + PartialEq + Serialize + DeserializeOwned {
    const KIND: Kind;

    fn id(&self) -> ItemId;

    fn user(&self) -> UserData {
        UserData::default()
    }

    fn set_user(&mut self, _user: UserData) {}

    /// Brings the derived tables from `old` to `new`; None stands for no row.
    fn derive(w: &mut Writer, key: i64, old: Option<&Self>, new: Option<&Self>) -> Result<()>;
}

pub(crate) struct Writer<'a> {
    tx: Transaction<'a>,
    keys: HashMap<(i64, ItemId), i64>,
    genres: HashMap<String, i64>,
    /// Written at the end, because an album's tracks nearly all share theirs.
    facets: HashMap<Facet, i64>,
    /// Albums whose quality and plays have to be worked out again.
    albums: HashSet<i64>,
}

/// The keys of what a track or an album is credited to and filed under.
#[derive(Default)]
struct Links {
    artists: BTreeSet<i64>,
    genres: BTreeSet<i64>,
}

#[derive(PartialEq, Eq, Hash)]
struct Facet {
    genre: i64,
    year: i64,
    quality: i64,
    artist: i64,
}

impl<'a> Writer<'a> {
    pub(crate) fn new(tx: Transaction<'a>) -> Self {
        Self {
            tx,
            keys: HashMap::new(),
            genres: HashMap::new(),
            facets: HashMap::new(),
            albums: HashSet::new(),
        }
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        self.settle_facets()?;
        self.settle_albums()?;
        self.tx.commit()
    }

    pub(crate) fn sql(&self, sql: &str) -> Result<CachedStatement<'_>> {
        self.tx.prepare_cached(sql)
    }

    /// True when anything a reader can see has changed.
    pub(crate) fn put<T: Row>(&mut self, row: &T) -> Result<bool> {
        let mut plain = row.clone();
        plain.set_user(UserData::default());
        let body = serde_json::to_string(&plain)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
        let (key, old) = match self.find(T::KIND, row.id())? {
            Some((key, Some(old))) if old == body => {
                return self.set_user(T::KIND, key, row.user());
            }
            Some((key, old)) => {
                self.sql("UPDATE item SET body = ?2 WHERE key = ?1")?
                    .execute(params![key, body])?;
                (key, old)
            }
            None => {
                let key = self
                    .sql("INSERT INTO item(kind, id, body) VALUES (?1, ?2, ?3)")?
                    .insert(params![T::KIND.code(), row.id().0, body])?;
                (key, None)
            }
        };
        let old = old.as_deref().map(parse::<T>).transpose()?;
        T::derive(self, key, old.as_ref(), Some(row))?;
        if old.is_some() {
            self.set_user(T::KIND, key, row.user())?;
        }
        Ok(true)
    }

    pub(crate) fn remove(&mut self, kind: Kind, id: ItemId) -> Result<bool> {
        match kind {
            Kind::Track => self.take_out::<Track>(id),
            Kind::Album => self.take_out::<Album>(id),
            Kind::Artist => self.take_out::<Artist>(id),
            Kind::Playlist => self.take_out::<Playlist>(id),
        }
    }

    fn take_out<T: Row>(&mut self, id: ItemId) -> Result<bool> {
        let Some((key, Some(body))) = self.find(T::KIND, id)? else {
            return Ok(false);
        };
        T::derive(self, key, Some(&parse(&body)?), None)?;
        // The key stays: a playlist may still name this track, and it can
        // come back under the same id.
        self.sql("UPDATE item SET body = NULL WHERE key = ?1")?
            .execute([key])?;
        Ok(true)
    }

    fn find(&self, kind: Kind, id: ItemId) -> Result<Option<(i64, Option<String>)>> {
        self.sql("SELECT key, body FROM item WHERE kind = ?1 AND id = ?2")?
            .query_row(params![kind.code(), id.0], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
    }

    /// The key of an id, made up now if this is the first time it is seen.
    fn key(&mut self, kind: Kind, id: ItemId) -> Result<i64> {
        let name = (kind.code(), id);
        if let Some(&key) = self.keys.get(&name) {
            return Ok(key);
        }
        let known = self
            .sql("SELECT key FROM item WHERE kind = ?1 AND id = ?2")?
            .query_row(params![name.0, id.0], |r| r.get(0))
            .optional()?;
        let key = match known {
            Some(key) => key,
            None => self
                .sql("INSERT INTO item(kind, id) VALUES (?1, ?2)")?
                .insert(params![name.0, id.0])?,
        };
        self.keys.insert(name, key);
        Ok(key)
    }

    pub(crate) fn set_user(&mut self, kind: Kind, key: i64, user: UserData) -> Result<bool> {
        if kind == Kind::Album {
            let sql = "UPDATE album SET favorite = ?2 WHERE key = ?1 AND favorite <> ?2";
            let changed = self.sql(sql)?.execute(params![key, user.favorite])?;
            return Ok(changed > 0);
        }
        let changed = self
            .sql(&format!(
                "UPDATE {} SET favorite = ?2, play_count = ?3, last_played = ?4
                 WHERE key = ?1 AND (favorite, play_count, last_played) IS NOT (?2, ?3, ?4)",
                kind.table()
            ))?
            .execute(params![
                key,
                user.favorite,
                user.play_count,
                user.last_played
            ])?;
        if changed > 0 && kind == Kind::Track {
            let place = self
                .sql("SELECT place FROM track WHERE key = ?1")?
                .query_row([key], |r| r.get(0))?;
            self.albums.extend(album_at(place));
        }
        Ok(changed > 0)
    }

    pub(crate) fn set_user_by_id(&mut self, id: ItemId, user: UserData) -> Result<bool> {
        let mut changed = false;
        for kind in [Kind::Track, Kind::Album, Kind::Artist] {
            if let Some((key, Some(_))) = self.find(kind, id)? {
                changed |= self.set_user(kind, key, user)?;
            }
        }
        Ok(changed)
    }

    pub(crate) fn set_entries(
        &mut self,
        playlist: ItemId,
        entries: &[PlaylistEntry],
    ) -> Result<()> {
        let playlist = self.key(Kind::Playlist, playlist)?;
        self.clear_entries(playlist)?;
        for (position, entry) in entries.iter().enumerate() {
            let track = self.key(Kind::Track, entry.track_id)?;
            self.sql("INSERT INTO playlist_entry VALUES (?1, ?2, ?3, ?4)")?
                .execute(params![playlist, position as i64, entry.entry_id, track])?;
        }
        Ok(())
    }

    fn clear_entries(&self, playlist: i64) -> Result<()> {
        self.sql("DELETE FROM playlist_entry WHERE playlist = ?1")?
            .execute([playlist])?;
        Ok(())
    }

    fn drop_row(&self, kind: Kind, key: i64) -> Result<()> {
        self.sql(&format!("DELETE FROM {} WHERE key = ?1", kind.table()))?
            .execute([key])?;
        Ok(())
    }

    fn set_terms(
        &self,
        kind: Kind,
        key: i64,
        old: Option<String>,
        new: Option<String>,
    ) -> Result<()> {
        if old == new {
            return Ok(());
        }
        let table = kind.table();
        if old.is_some() {
            self.sql(&format!("DELETE FROM {table}_search WHERE rowid = ?1"))?
                .execute([key])?;
        }
        if let Some(terms) = new {
            self.sql(&format!(
                "INSERT INTO {table}_search(rowid, terms) VALUES (?1, ?2)"
            ))?
            .execute(params![key, terms])?;
        }
        Ok(())
    }

    fn links<'r>(
        &mut self,
        artists: impl Iterator<Item = &'r ArtistRef>,
        genres: &[String],
    ) -> Result<Links> {
        let ids = artists.filter_map(|a| a.id);
        let artists = ids.map(|id| self.key(Kind::Artist, id));
        Ok(Links {
            artists: artists.collect::<Result<_>>()?,
            genres: self.genre_keys(genres)?,
        })
    }

    /// "Rock" and "rock" are one genre, shown the way it was first spelled.
    fn genre_keys(&mut self, genres: &[String]) -> Result<BTreeSet<i64>> {
        let mut keys = BTreeSet::new();
        for name in genres {
            if let Some(&key) = self.genres.get(name) {
                keys.insert(key);
                continue;
            }
            let folded = fold(name);
            if folded.is_empty() {
                continue;
            }
            let known = self
                .sql("SELECT key FROM genre WHERE folded = ?1")?
                .query_row([&folded], |r| r.get(0))
                .optional()?;
            let key = match known {
                Some(key) => key,
                None => self
                    .sql("INSERT INTO genre(folded, name) VALUES (?1, ?2)")?
                    .insert([&folded, name.trim()])?,
            };
            self.genres.insert(name.clone(), key);
            keys.insert(key);
        }
        Ok(keys)
    }

    fn relink(&self, kind: Kind, key: i64, old: &Links, new: &Links) -> Result<()> {
        for (column, old, new) in [
            ("artist", &old.artists, &new.artists),
            ("genre", &old.genres, &new.genres),
        ] {
            let table = format!("{}_{column}", kind.table());
            for gone in old.difference(new) {
                let sql = format!("DELETE FROM {table} WHERE {column} = ?1 AND key = ?2");
                self.sql(&sql)?.execute([*gone, key])?;
            }
            for added in new.difference(old) {
                let sql = format!("INSERT INTO {table} VALUES (?1, ?2)");
                self.sql(&sql)?.execute([*added, key])?;
            }
        }
        Ok(())
    }

    /// The links of a track. It is also counted into the facets of its
    /// artists, or with a `change` of -1 out of them.
    fn track_links(&mut self, track: &Track, change: i64) -> Result<Links> {
        let artists = track.artists.iter().chain(&track.album_artists);
        let links = self.links(artists, &track.genres)?;
        for &artist in &links.artists {
            for &genre in iter::once(&0).chain(&links.genres) {
                let facet = Facet {
                    genre,
                    year: track.year.map_or(NO_YEAR, i64::from),
                    quality: Quality::of(track.format.as_ref()).0,
                    artist,
                };
                *self.facets.entry(facet).or_default() += change;
            }
        }
        if let Some(album) = track.album_id {
            let album = self.key(Kind::Album, album)?;
            self.albums.insert(album);
        }
        Ok(links)
    }

    /// The album's own row decides, because the tags of its tracks can differ
    /// and would pull the album apart.
    fn shelf(&self, album: i64, track: &Track) -> Result<Shelf> {
        let shelf = self
            .sql("SELECT artist_key, year, name_key FROM album WHERE key = ?1")?
            .query_row([album], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        Ok(shelf.unwrap_or_else(|| {
            let artist = track.album_artists.first().or(track.artists.first());
            let artist = artist.map_or("", |a| &a.name);
            (sort_key(artist), track.year, sort_key(&track.album))
        }))
    }

    /// Puts an album's tracks where they belong once its own row has changed.
    fn shelve_tracks(&self, album: i64) -> Result<()> {
        let (first, last) = places(album);
        let tracks = self
            .sql(
                "SELECT t.key, i.body FROM track t JOIN item i ON i.key = t.key
                 WHERE t.place BETWEEN ?1 AND ?2",
            )?
            .query_map([first, last], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<(i64, String)>>>()?;
        for (key, body) in tracks {
            let (artist, year, title) = self.shelf(album, &parse(&body)?)?;
            self.sql(
                "UPDATE track SET artist_key = ?2, album_year = ?3, album_key = ?4 WHERE key = ?1",
            )?
            .execute(params![key, artist, year, title])?;
        }
        Ok(())
    }

    fn settle_facets(&mut self) -> Result<()> {
        for (facet, change) in std::mem::take(&mut self.facets) {
            if change == 0 {
                continue;
            }
            let Facet {
                genre,
                year,
                quality,
                artist,
            } = facet;
            let left: i64 = self
                .sql(
                    "INSERT INTO artist_facet VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT DO UPDATE SET tracks = tracks + excluded.tracks
                     RETURNING tracks",
                )?
                .query_row(params![genre, year, quality, artist, change], |r| r.get(0))?;
            if left <= 0 {
                self.sql(
                    "DELETE FROM artist_facet
                     WHERE genre = ?1 AND year = ?2 AND quality = ?3 AND artist = ?4",
                )?
                .execute([genre, year, quality, artist])?;
            }
        }
        Ok(())
    }

    fn settle_albums(&mut self) -> Result<()> {
        for album in std::mem::take(&mut self.albums) {
            let (first, last) = places(album);
            let (mut seen, mut plays, mut latest) = (0i64, 0i64, None);
            let mut stmt = self.sql(
                "SELECT quality, play_count, last_played FROM track WHERE place BETWEEN ?1 AND ?2",
            )?;
            let mut tracks = stmt.query([first, last])?;
            while let Some(track) = tracks.next()? {
                seen |= track.get::<_, i64>(0)?;
                plays += track.get::<_, i64>(1)?;
                latest = latest.max(track.get::<_, Option<i64>>(2)?);
            }
            // The count goes back into a u32.
            let plays = plays.min(u32::MAX.into());
            self.sql(
                "UPDATE album SET quality = ?2, play_count = ?3, last_played = ?4
                 WHERE key = ?1 AND (quality, play_count, last_played) IS NOT (?2, ?3, ?4)",
            )?
            .execute(params![album, seen, plays, latest])?;
        }
        Ok(())
    }
}

pub(crate) fn parse<T: DeserializeOwned>(body: &str) -> Result<T> {
    serde_json::from_str(body).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, e.into())
    })
}

/// An album's key, then the disc, then the track number, in one integer. It
/// keeps an album's tracks together and in order, and two albums of the same
/// name apart. A track without a number goes last.
fn place(album: i64, disc: Option<u32>, number: Option<u32>) -> i64 {
    let disc = disc.unwrap_or(1).min(0xff);
    let number = number.unwrap_or(u32::MAX).min(0xffff);
    album << 24 | i64::from(disc) << 16 | i64::from(number)
}

/// The album of a track in this place, if it has one.
fn album_at(place: i64) -> Option<i64> {
    Some(place >> 24).filter(|album| *album != 0)
}

/// The first and the last place an album's tracks can have.
pub(crate) fn places(album: i64) -> (i64, i64) {
    let first = album << 24;
    (first, first | 0xff_ffff)
}

fn names(refs: &[ArtistRef]) -> impl Iterator<Item = &str> {
    refs.iter().map(|a| a.name.as_str())
}

/// The sort key of an album's artist, its year, and the sort key of its title.
type Shelf = (Vec<u8>, Option<i32>, Vec<u8>);

impl Row for Track {
    const KIND: Kind = Kind::Track;

    fn id(&self) -> ItemId {
        self.id
    }

    fn user(&self) -> UserData {
        self.user
    }

    fn set_user(&mut self, user: UserData) {
        self.user = user;
    }

    fn derive(w: &mut Writer, key: i64, old: Option<&Self>, new: Option<&Self>) -> Result<()> {
        let mut links = |track: Option<&Self>, change| match track {
            Some(t) => w.track_links(t, change),
            None => Ok(Links::default()),
        };
        let (was, now) = (links(old, -1)?, links(new, 1)?);
        w.relink(Self::KIND, key, &was, &now)?;
        let terms = |t: &Self| {
            let artists = names(&t.artists).chain(names(&t.album_artists));
            search_terms(artists.chain([t.title.as_str(), t.album.as_str()]))
        };
        w.set_terms(Self::KIND, key, old.map(terms), new.map(terms))?;

        let Some(track) = new else {
            return w.drop_row(Self::KIND, key);
        };
        let album = match track.album_id {
            Some(id) => w.key(Kind::Album, id)?,
            None => 0,
        };
        let (artist, album_year, title) = w.shelf(album, track)?;
        w.sql(
            "INSERT INTO track(key, name_key, match_name, favorite, play_count, last_played,
                 artist_key, year, added_at, quality, album_year, album_key, place)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT DO UPDATE SET name_key = excluded.name_key,
                 match_name = excluded.match_name, artist_key = excluded.artist_key,
                 year = excluded.year, added_at = excluded.added_at,
                 quality = excluded.quality, album_year = excluded.album_year,
                 album_key = excluded.album_key, place = excluded.place",
        )?
        .execute(params![
            key,
            sort_key(&track.title),
            match_name(&track.title),
            track.user.favorite,
            track.user.play_count,
            track.user.last_played,
            artist,
            track.year,
            track.added_at,
            Quality::of(track.format.as_ref()).0,
            album_year,
            title,
            place(album, track.disc, track.number),
        ])?;
        Ok(())
    }
}

impl Row for Album {
    const KIND: Kind = Kind::Album;

    fn id(&self) -> ItemId {
        self.id
    }

    fn user(&self) -> UserData {
        self.user
    }

    fn set_user(&mut self, user: UserData) {
        self.user = user;
    }

    fn derive(w: &mut Writer, key: i64, old: Option<&Self>, new: Option<&Self>) -> Result<()> {
        let mut links = |album: Option<&Self>| match album {
            Some(a) => w.links(a.artists.iter(), &a.genres),
            None => Ok(Links::default()),
        };
        let (was, now) = (links(old)?, links(new)?);
        w.relink(Self::KIND, key, &was, &now)?;
        let terms = |a: &Self| search_terms(names(&a.artists).chain([a.title.as_str()]));
        w.set_terms(Self::KIND, key, old.map(terms), new.map(terms))?;

        let Some(album) = new else {
            w.drop_row(Self::KIND, key)?;
            return w.shelve_tracks(key);
        };
        w.sql(
            "INSERT INTO album(key, name_key, match_name, favorite, play_count,
                 artist_key, year, added_at, quality)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, 0)
             ON CONFLICT DO UPDATE SET name_key = excluded.name_key,
                 match_name = excluded.match_name, artist_key = excluded.artist_key,
                 year = excluded.year, added_at = excluded.added_at",
        )?
        .execute(params![
            key,
            sort_key(&album.title),
            match_name(&album.title),
            album.user.favorite,
            sort_key(names(&album.artists).next().unwrap_or_default()),
            album.year,
            album.added_at,
        ])?;
        w.albums.insert(key);
        let is_moved = |old: &Self| {
            let artist = names(&old.artists).next() != names(&album.artists).next();
            artist || old.year != album.year || old.title != album.title
        };
        if old.is_none_or(is_moved) {
            w.shelve_tracks(key)?;
        }
        Ok(())
    }
}

impl Row for Artist {
    const KIND: Kind = Kind::Artist;

    fn id(&self) -> ItemId {
        self.id
    }

    fn user(&self) -> UserData {
        self.user
    }

    fn set_user(&mut self, user: UserData) {
        self.user = user;
    }

    fn derive(w: &mut Writer, key: i64, old: Option<&Self>, new: Option<&Self>) -> Result<()> {
        let user = new.map(Row::user).unwrap_or_default();
        derive_name(
            w,
            Self::KIND,
            key,
            old.map(|a| &*a.name),
            new.map(|a| &*a.name),
            user,
        )
    }
}

impl Row for Playlist {
    const KIND: Kind = Kind::Playlist;

    fn id(&self) -> ItemId {
        self.id
    }

    fn derive(w: &mut Writer, key: i64, old: Option<&Self>, new: Option<&Self>) -> Result<()> {
        if new.is_none() {
            w.clear_entries(key)?;
        }
        let user = UserData::default();
        derive_name(
            w,
            Self::KIND,
            key,
            old.map(|p| &*p.name),
            new.map(|p| &*p.name),
            user,
        )
    }
}

/// For the kinds that have nothing but a name.
fn derive_name(
    w: &Writer,
    kind: Kind,
    key: i64,
    old: Option<&str>,
    new: Option<&str>,
    user: UserData,
) -> Result<()> {
    let terms = |name: &str| search_terms([name]);
    w.set_terms(kind, key, old.map(terms), new.map(terms))?;
    let Some(name) = new else {
        return w.drop_row(kind, key);
    };
    w.sql(&format!(
        "INSERT INTO {}(key, name_key, match_name, favorite, play_count, last_played)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT DO UPDATE SET name_key = excluded.name_key, match_name = excluded.match_name",
        kind.table()
    ))?
    .execute(params![
        key,
        sort_key(name),
        match_name(name),
        user.favorite,
        user.play_count,
        user.last_played,
    ])?;
    Ok(())
}
