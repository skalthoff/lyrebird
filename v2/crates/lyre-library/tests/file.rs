//! The file itself: what survives a restart, and what happens to a bad one.
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use common::*;
use lyre_library::{Filter, Kind, Library, LibraryError, Sort};
use rusqlite::Connection;
use serde_json::json;

fn payloads(library: &Library) -> Vec<serde_json::Value> {
    let items = library.outbox(100).unwrap();
    items.into_iter().map(|i| i.payload).collect()
}

fn set_aside(folder: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(folder).unwrap().map(|f| f.unwrap().path());
    let mut old: Vec<PathBuf> = files
        .filter(|f| f.to_string_lossy().contains(".old-"))
        .collect();
    old.sort();
    old
}

/// Overwrites pages of a table or an index: the one at `only`, or all.
fn damage(file: &Path, name: &str, only: Option<usize>) {
    let conn = Connection::open(file).unwrap();
    let mut stmt = conn
        .prepare("SELECT pgoffset, pgsize FROM dbstat WHERE name = ?1 ORDER BY path")
        .unwrap();
    let pages: Vec<(u64, i64)> = stmt
        .query_map([name], |r| {
            Ok((r.get::<_, i64>(0)?.unsigned_abs(), r.get(1)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    drop(stmt);
    drop(conn);
    assert!(!pages.is_empty(), "{name}");
    let mut file = fs::OpenOptions::new().write(true).open(file).unwrap();
    let chosen = |n: &usize| only.is_none_or(|o| o == *n);
    for n in (0..pages.len()).filter(chosen) {
        let (offset, size) = pages[n];
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&vec![0x5a; size as usize]).unwrap();
    }
}

fn fill(file: &Path) {
    let library = Library::open(file).unwrap();
    library
        .apply(&of_tracks((0..500).map(|n| track(n, "t", "x")).collect()))
        .unwrap();
    library.set_state("sync.checkpoint", "123").unwrap();
    library.outbox_push(&json!({"favorite": 1})).unwrap();
    let second = library.outbox_push(&json!({"favorite": 2})).unwrap();
    library.outbox_failed(second).unwrap();
}

#[test]
fn everything_survives_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("deeper/still/library.db");
    fill(&file);
    let library = Library::open(&file).unwrap();
    assert_eq!(library.count(Kind::Track, &Filter::default()).unwrap(), 500);
    assert_eq!(
        library.state("sync.checkpoint").unwrap().as_deref(),
        Some("123")
    );
    assert_eq!(library.state("other").unwrap(), None);
    let outbox = library.outbox(100).unwrap();
    assert_eq!(
        payloads(&library),
        [json!({"favorite": 1}), json!({"favorite": 2})]
    );
    assert_eq!((outbox[0].attempts, outbox[1].attempts), (0, 1));

    library.outbox_done(outbox[1].seq).unwrap();
    let next = library.outbox_push(&json!(3)).unwrap();
    assert!(next > outbox[1].seq, "a number is never used twice");
    assert_eq!(library.outbox(1).unwrap()[0].seq, outbox[0].seq);
}

#[test]
fn closing_leaves_a_single_file() {
    let (folder, library) = open();
    library.apply(&of_tracks(vec![track(1, "t", "x")])).unwrap();
    library.tracks(&by(Sort::Name), 0, 10).unwrap();
    drop(library);
    let files = fs::read_dir(folder.path()).unwrap();
    let names: Vec<_> = files.map(|f| f.unwrap().file_name()).collect();
    assert_eq!(names, ["library.db"]);
}

#[test]
fn a_newer_file_is_left_alone() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    let conn = Connection::open(&file).unwrap();
    conn.pragma_update(None, "user_version", 1000).unwrap();
    drop(conn);
    assert!(matches!(Library::open(&file), Err(LibraryError::TooNew)));
    let conn = Connection::open(&file).unwrap();
    let tracks: i64 = conn
        .query_row("SELECT count(*) FROM track", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tracks, 500);
    assert!(set_aside(folder.path()).is_empty());
}

#[test]
fn an_older_file_is_replaced_and_its_outbox_kept() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    let conn = Connection::open(&file).unwrap();
    conn.pragma_update(None, "user_version", -1).unwrap();
    drop(conn);
    let library = Library::open(&file).unwrap();
    assert_eq!(library.count(Kind::Track, &Filter::default()).unwrap(), 0);
    assert_eq!(library.state("sync.checkpoint").unwrap(), None);
    assert_eq!(
        payloads(&library),
        [json!({"favorite": 1}), json!({"favorite": 2})]
    );
    assert_eq!(set_aside(folder.path()).len(), 1);
}

#[test]
fn only_the_latest_of_the_replaced_files_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    let other = folder.path().join("library.db.backup");
    fs::write(&other, "someone's own").unwrap();
    for first in [true, false] {
        fill(&file);
        let conn = Connection::open(&file).unwrap();
        conn.pragma_update(None, "user_version", -1).unwrap();
        drop(conn);
        let library = Library::open(&file).unwrap();
        assert_eq!(library.count(Kind::Track, &Filter::default()).unwrap(), 0);
        assert_eq!(set_aside(folder.path()).len(), 1, "{first}");
    }
    assert!(other.exists());
}

/// The state a crash leaves between the two moves of a replacement.
#[test]
fn a_replacement_that_was_cut_short_is_finished() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    fs::rename(&file, folder.path().join("library.db-new")).unwrap();
    let (old_folder, old) = open();
    old.apply(&of_tracks(vec![track(1, "old", "x")])).unwrap();
    let log = "library.db-wal";
    fs::copy(old_folder.path().join(log), folder.path().join(log)).unwrap();
    let library = Library::open(&file).unwrap();
    assert_eq!(payloads(&library).len(), 2);
    assert_eq!(library.count(Kind::Track, &Filter::default()).unwrap(), 500);
}

#[test]
fn a_replacement_that_fails_leaves_the_outbox_alone() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    let conn = Connection::open(&file).unwrap();
    conn.pragma_update(None, "user_version", -1).unwrap();
    drop(conn);
    let blocked = folder.path().join("library.db-new");
    fs::create_dir(&blocked).unwrap();
    assert!(Library::open(&file).is_err());
    fs::remove_dir(&blocked).unwrap();
    let library = Library::open(&file).unwrap();
    assert_eq!(payloads(&library).len(), 2);
}

#[test]
fn a_file_that_lost_its_version_is_replaced() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    let conn = Connection::open(&file).unwrap();
    conn.pragma_update(None, "user_version", 0).unwrap();
    drop(conn);
    assert_eq!(payloads(&Library::open(&file).unwrap()).len(), 2);
}

#[test]
fn a_file_that_is_no_database_is_moved_aside() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    let garbage = b"not a database, but longer than its header would be".repeat(40);
    fs::write(&file, &garbage).unwrap();
    let library = Library::open(&file).unwrap();
    assert_eq!(library.count(Kind::Track, &Filter::default()).unwrap(), 0);
    assert_eq!(fs::read(&set_aside(folder.path())[0]).unwrap(), garbage);
}

#[test]
fn a_damaged_library_is_rebuilt_with_its_outbox() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    damage(&file, "track_by_name_key", None);

    let library = Library::open(&file).unwrap();
    assert!(library.tracks(&by(Sort::Name), 0, 10).is_err());
    drop(library);
    let library = Library::open(&file).unwrap();
    assert_eq!(library.count(Kind::Track, &Filter::default()).unwrap(), 0);
    assert_eq!(
        library.state("sync.checkpoint").unwrap(),
        None,
        "the next sync has to be a full one"
    );
    assert_eq!(
        payloads(&library),
        [json!({"favorite": 1}), json!({"favorite": 2})]
    );
    assert_eq!(library.outbox(2).unwrap()[1].attempts, 1);
    library.apply(&of_tracks(vec![track(1, "t", "x")])).unwrap();
    assert_eq!(library.tracks(&by(Sort::Name), 0, 10).unwrap().len(), 1);
    assert_eq!(set_aside(folder.path()).len(), 1);
    drop(library);

    let library = Library::open(&file).unwrap();
    assert_eq!(
        library.count(Kind::Track, &Filter::default()).unwrap(),
        1,
        "rebuilt only once"
    );
}

#[test]
fn a_damaged_outbox_doesnt_stop_the_library() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    damage(&file, "outbox", None);
    let library = Library::open(&file).unwrap();
    assert!(library.outbox(10).is_err());
    drop(library);
    let library = Library::open(&file).unwrap();
    assert!(payloads(&library).is_empty());
    library.outbox_push(&json!(1)).unwrap();
    assert_eq!(set_aside(folder.path()).len(), 1);
}

#[test]
fn what_can_be_read_of_a_damaged_outbox_is_kept() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    let library = Library::open(&file).unwrap();
    for n in 0..100 {
        let payload = json!({"n": n, "text": "x".repeat(400)});
        library.outbox_push(&payload).unwrap();
    }
    drop(library);
    // The first page is the root, so this is one of about a dozen leaves.
    damage(&file, "outbox", Some(3));
    let conn = Connection::open(&file).unwrap();
    conn.execute("UPDATE outbox SET payload = '{' WHERE seq = 99", [])
        .unwrap();
    drop(conn);

    let library = Library::open(&file).unwrap();
    assert!(library.outbox(1000).is_err());
    drop(library);
    let library = Library::open(&file).unwrap();
    let kept: Vec<i64> = library
        .outbox(1000)
        .unwrap()
        .iter()
        .map(|i| i.seq)
        .collect();
    assert!(kept.len() > 80, "{kept:?}");
    assert!(kept.contains(&1) && kept.contains(&100) && !kept.contains(&99));
    assert!(kept.is_sorted());
}

#[test]
fn a_value_that_cant_be_read_counts_as_damage() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("library.db");
    fill(&file);
    let conn = Connection::open(&file).unwrap();
    conn.execute("UPDATE track SET play_count = -1", [])
        .unwrap();
    drop(conn);
    let first = |library: &Library| library.tracks(&by(Sort::Name), 0, 1);
    assert!(first(&Library::open(&file).unwrap()).is_err());
    assert!(first(&Library::open(&file).unwrap()).unwrap().is_empty());
}
