//! The tables, and opening them whatever state the file is in.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, Row, params};

use crate::order::Order;
use crate::write::parse;
use crate::{Kind, LibraryError, OutboxItem, Result};

/// Raise this whenever the tables, the JSON of a stored type, or what `text`
/// makes of a name change. An older file is then replaced by an empty one,
/// which the next sync fills.
const SCHEMA: i64 = 1;

pub(crate) const KINDS: [Kind; 4] = [Kind::Track, Kind::Album, Kind::Artist, Kind::Playlist];

impl Kind {
    /// The name of the kind's table, and the start of the names of its others.
    pub(crate) fn table(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
        }
    }

    pub(crate) fn code(self) -> i64 {
        match self {
            Self::Track => 1,
            Self::Album => 2,
            Self::Artist => 3,
            Self::Playlist => 4,
        }
    }
}

/// The year of tracks without one, below any `i32`.
pub(crate) const NO_YEAR: i64 = i32::MIN as i64 - 1;

const TABLES: &str = "
-- Gives every id a small integer key, including ids that are only referred to
-- so far; those have no body.
CREATE TABLE item(
    key INTEGER PRIMARY KEY,
    kind INTEGER NOT NULL,
    id BLOB NOT NULL,
    body TEXT,
    UNIQUE(kind, id)
);

-- What rows are sorted, filtered and searched by. `quality` is a `Quality`;
-- an album has the bits of all its tracks. The server counts plays on tracks
-- only, so an album's own come from its tracks too.
CREATE TABLE track(
    key INTEGER PRIMARY KEY,
    name_key BLOB NOT NULL,
    match_name TEXT NOT NULL,
    favorite INTEGER NOT NULL,
    play_count INTEGER NOT NULL,
    last_played INTEGER,
    artist_key BLOB NOT NULL,
    year INTEGER,
    added_at INTEGER NOT NULL,
    quality INTEGER NOT NULL,
    album_year INTEGER,
    album_key BLOB NOT NULL,
    place INTEGER NOT NULL
);
CREATE INDEX track_place ON track(place, quality, play_count, last_played);
CREATE TABLE album(
    key INTEGER PRIMARY KEY,
    name_key BLOB NOT NULL,
    match_name TEXT NOT NULL,
    favorite INTEGER NOT NULL,
    play_count INTEGER NOT NULL,
    last_played INTEGER,
    artist_key BLOB NOT NULL,
    year INTEGER,
    added_at INTEGER NOT NULL,
    quality INTEGER NOT NULL
);
CREATE TABLE artist(
    key INTEGER PRIMARY KEY,
    name_key BLOB NOT NULL,
    match_name TEXT NOT NULL,
    favorite INTEGER NOT NULL,
    play_count INTEGER NOT NULL,
    last_played INTEGER
);
CREATE TABLE playlist(
    key INTEGER PRIMARY KEY,
    name_key BLOB NOT NULL,
    match_name TEXT NOT NULL,
    favorite INTEGER NOT NULL,
    play_count INTEGER NOT NULL,
    last_played INTEGER
);

CREATE TABLE genre(
    key INTEGER PRIMARY KEY,
    folded TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL
);
CREATE TABLE track_artist(artist INTEGER, key INTEGER, PRIMARY KEY(artist, key)) WITHOUT ROWID;
CREATE TABLE album_artist(artist INTEGER, key INTEGER, PRIMARY KEY(artist, key)) WITHOUT ROWID;
CREATE TABLE track_genre(genre INTEGER, key INTEGER, PRIMARY KEY(genre, key)) WITHOUT ROWID;
CREATE TABLE album_genre(genre INTEGER, key INTEGER, PRIMARY KEY(genre, key)) WITHOUT ROWID;

-- How many of an artist's tracks share these properties, so that a filter on
-- the artists doesn't have to read the tracks. Genre 0 stands for any.
CREATE TABLE artist_facet(
    genre INTEGER,
    year INTEGER,
    quality INTEGER,
    artist INTEGER,
    tracks INTEGER NOT NULL,
    PRIMARY KEY(genre, year, quality, artist)
) WITHOUT ROWID;

CREATE TABLE playlist_entry(
    playlist INTEGER,
    position INTEGER,
    entry_id TEXT NOT NULL,
    track INTEGER NOT NULL,
    PRIMARY KEY(playlist, position)
) WITHOUT ROWID;

CREATE TABLE state(key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
-- AUTOINCREMENT, so a late `outbox_done` can't hit a newer entry.
CREATE TABLE outbox(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    payload TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0
);
";

fn create(conn: &mut Connection, outbox: &BTreeMap<i64, OutboxItem>) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(TABLES)?;
    for kind in KINDS {
        let table = kind.table();
        for order in Order::all(kind) {
            tx.execute_batch(&order.create_index())?;
        }
        // The terms are folded beforehand, so the tokenizer only has to split
        // at spaces.
        tx.execute_batch(&format!(
            "CREATE INDEX {table}_match ON {table}(match_name, play_count, favorite);
             CREATE VIRTUAL TABLE {table}_search USING fts5(
                 terms, content='', contentless_delete=1, detail=none,
                 tokenize='ascii', prefix='1 2'
             );"
        ))?;
    }
    for item in outbox.values() {
        tx.execute(
            "INSERT INTO outbox(seq, payload, attempts) VALUES (?1, ?2, ?3)",
            params![item.seq, item.payload.to_string(), item.attempts],
        )?;
    }
    tx.pragma_update(None, "user_version", SCHEMA)?;
    tx.commit()
}

fn connect(file: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(file, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    // The outbox is the one thing here the server can't replace, so a commit
    // has to survive a power cut. On macOS that also takes `fullfsync`.
    conn.pragma_update(None, "synchronous", "full")?;
    conn.pragma_update(None, "fullfsync", true)?;
    conn.set_prepared_statement_cache_capacity(128);
    Ok(conn)
}

pub(crate) fn reader(file: &Path) -> rusqlite::Result<Connection> {
    connect(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

const CREATE: OpenFlags = OpenFlags::SQLITE_OPEN_READ_WRITE.union(OpenFlags::SQLITE_OPEN_CREATE);

fn writer(file: &Path) -> rusqlite::Result<Connection> {
    let conn = connect(file, CREATE)?;
    conn.pragma_update(None, "journal_mode", "wal")?;
    conn.pragma_update(None, "cache_size", -65_536)?;
    // `trim_log` does this instead.
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    Ok(conn)
}

/// Every page of an import touches much the same parts of the file, so letting
/// the log grow this far saves writing them again and again.
const LARGE_LOG: u64 = 64 << 20;

/// Empties the write-ahead log into the file when it has grown large. SQLite's
/// own way only starts the log over if no read is running at that moment, so
/// under constant reading it would grow without end.
pub(crate) fn trim_log(conn: &Connection, file: &Path) {
    let log = fs::metadata(with_suffix(file, "-wal"));
    if log.is_ok_and(|l| l.len() > LARGE_LOG)
        && let Err(error) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    {
        tracing::warn!(%error, "couldn't empty the library's log");
    }
}

/// Opens the file for writing, creating it or starting it over if need be.
pub(crate) fn open(file: &Path) -> Result<Connection> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    if !file.exists() && replacement(file).exists() {
        put_in_place(file)?;
    }
    match check(file) {
        Ok(Some(conn)) => Ok(conn),
        Ok(None) => start_over(file),
        Err(LibraryError::Database(error)) if is_damage(&error) => start_over(file),
        Err(error) => Err(error),
    }
}

/// None when the file can be read but has to be replaced.
fn check(file: &Path) -> Result<Option<Connection>> {
    let mut conn = writer(file)?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version > SCHEMA {
        return Err(LibraryError::TooNew);
    }
    if suspect(file).exists() {
        return Ok(None);
    }
    let blank = conn.query_row("SELECT count(*) = 0 FROM sqlite_schema", [], |r| r.get(0))?;
    if version == 0 && blank {
        create(&mut conn, &BTreeMap::new())?;
    } else if version < SCHEMA {
        return Ok(None);
    }
    Ok(Some(conn))
}

/// Left beside the database when a query finds damage, because checking all of
/// a large file on every launch would take too long.
fn suspect(file: &Path) -> PathBuf {
    with_suffix(file, "-damaged")
}

pub(crate) fn is_damage(error: &rusqlite::Error) -> bool {
    use rusqlite::Error::*;
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    match error {
        SqliteFailure(e, _) => matches!(e.code, DatabaseCorrupt | NotADatabase),
        // A stored value that can't be read back.
        FromSqlConversionFailure(..)
        | InvalidColumnType(..)
        | IntegralValueOutOfRange(..)
        | Utf8Error(..) => true,
        _ => false,
    }
}

pub(crate) fn mark_suspect(file: &Path, error: &rusqlite::Error) {
    tracing::error!(%error, "the library is damaged and will be rebuilt when it is next opened");
    if let Err(error) = fs::write(suspect(file), "") {
        tracing::error!(%error, "couldn't mark the library as damaged");
    }
}

/// Where the next library is built. It is complete whenever `file` is missing.
fn replacement(file: &Path) -> PathBuf {
    with_suffix(file, "-new")
}

/// Moves the file aside and starts an empty one that keeps the outbox. The new
/// one is finished first, so a full disk or a crash can't cost the outbox.
fn start_over(file: &Path) -> Result<Connection> {
    let (outbox, outcome) = salvage_outbox(file);
    let kept = outbox.len();
    match outcome {
        Ok(()) => tracing::warn!(kept, "starting the library over with its outbox"),
        Err(error) => tracing::error!(
            %error, kept,
            "starting the library over; changes the server hasn't heard about may be lost"
        ),
    }
    let new = replacement(file);
    remove_if_there(&new)?;
    create(&mut connect(&new, CREATE)?, &outbox)?;
    put_in_place(file)?;
    remove_if_there(&suspect(file))?;
    Ok(writer(file)?)
}

/// Moves what there is of the old library aside, and the new one to its place.
fn put_in_place(file: &Path) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH);
    let stamp = stamp.unwrap_or_default().as_secs();
    let aside = (0..)
        .map(|n| with_suffix(file, &format!(".old-{}", stamp + n)))
        .find(|name| !name.exists())
        .unwrap_or_else(|| with_suffix(file, ".old"));
    // A write-ahead log left behind would be replayed into the new file.
    for part in ["", "-wal", "-shm"] {
        unless_missing(fs::rename(
            with_suffix(file, part),
            with_suffix(&aside, part),
        ))?;
    }
    fs::rename(replacement(file), file)?;
    tracing::warn!(aside = %aside.display(), "replaced the library");
    if let Err(error) = remove_older(file, &aside) {
        tracing::warn!(%error, "couldn't remove an older library");
    }
    Ok(())
}

/// Each is as large as the library, and only the latest is of any use to
/// someone looking for what went wrong.
fn remove_older(file: &Path, latest: &Path) -> std::io::Result<()> {
    let (Some(folder), Some(start), Some(kept)) = (
        file.parent(),
        with_suffix(file, ".old-").file_name().map(OsString::from),
        latest.file_name(),
    ) else {
        return Ok(());
    };
    let starts =
        |name: &OsStr, with: &OsStr| name.as_encoded_bytes().starts_with(with.as_encoded_bytes());
    for entry in fs::read_dir(folder)? {
        let name = entry?.file_name();
        if starts(&name, &start) && !starts(&name, kept) {
            fs::remove_file(folder.join(name))?;
        }
    }
    Ok(())
}

fn remove_if_there(file: &Path) -> Result<()> {
    unless_missing(fs::remove_file(file))
}

fn unless_missing(result: std::io::Result<()>) -> Result<()> {
    match result {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// What can still be read of the outbox, and what stopped it from being all.
fn salvage_outbox(file: &Path) -> (BTreeMap<i64, OutboxItem>, rusqlite::Result<()>) {
    let mut kept = BTreeMap::new();
    let mut outcome = Ok(());
    // A damaged page ends the reading, so it is read from both ends.
    for direction in ["ASC", "DESC"] {
        let read = (|| {
            let conn = connect(file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            let sql = format!("{OUTBOX} ORDER BY seq {direction}");
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                match outbox_item(row) {
                    Ok(item) => drop(kept.insert(item.seq, item)),
                    Err(error) => outcome = Err(error),
                }
            }
            Ok(())
        })();
        if read.is_err() {
            outcome = read;
        }
    }
    (kept, outcome)
}

pub(crate) const OUTBOX: &str = "SELECT seq, payload, attempts FROM outbox";

pub(crate) fn outbox_item(row: &Row) -> rusqlite::Result<OutboxItem> {
    Ok(OutboxItem {
        seq: row.get(0)?,
        payload: parse(row.get_ref(1)?.as_str()?)?,
        attempts: row.get(2)?,
    })
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(file);
    name.push(suffix);
    name.into()
}
