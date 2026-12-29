//! Taking in rows: what changes, what stays.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use lyre_library::{Batch, Changed, Filter, Kind, Library, Query, Sort};
use lyre_model::{Album, ItemId, Track, UserData};
use rusqlite::Connection;

const HEARD: UserData = UserData {
    favorite: true,
    play_count: 7,
    last_played: Some(1_700_000_000),
};

#[test]
fn only_real_changes_are_reported() {
    let (_folder, library) = open();
    let mut batch = Batch {
        tracks: vec![track(1, "One", "x"), track(2, "Two", "x")],
        albums: vec![album(1, "Album", "x")],
        artists: vec![artist("x")],
        playlists: vec![playlist(1, "Mix")],
    };
    let all = Changed {
        tracks: 2,
        albums: 1,
        artists: 1,
        playlists: 1,
    };
    assert_eq!(library.apply(&batch).unwrap(), all);
    assert_eq!(library.apply(&batch).unwrap(), Changed::default());

    batch.tracks[1].gain_db = Some(1.5);
    batch.albums[0].user.favorite = true;
    let changed = library.apply(&batch).unwrap();
    assert_eq!((changed.tracks, changed.albums, changed.artists), (1, 1, 0));
    assert_eq!(
        library.track(track_id(2)).unwrap().unwrap(),
        batch.tracks[1]
    );
    assert_eq!(
        library.album(album_id(1)).unwrap().unwrap(),
        batch.albums[0]
    );
}

/// The server counts plays on tracks only.
#[test]
fn an_album_was_played_when_its_tracks_were() {
    let (_folder, library) = open();
    let on_album = |n: u64| Track {
        album_id: Some(album_id(1)),
        ..track(n, "Song", "x")
    };
    let batch = Batch {
        tracks: vec![on_album(1), on_album(2)],
        albums: vec![album(1, "Album", "x"), album(2, "Another", "a")],
        ..Batch::default()
    };
    library.apply(&batch).unwrap();
    let plays = || {
        let user = library.album(album_id(1)).unwrap().unwrap().user;
        (user.play_count, user.last_played)
    };
    assert_eq!(plays(), (0, None));

    let once = UserData {
        favorite: false,
        play_count: 1,
        last_played: Some(1_700_000_500),
    };
    library.apply_user_data(&[(track_id(1), HEARD)]).unwrap();
    library.apply_user_data(&[(track_id(2), once)]).unwrap();
    assert_eq!(plays(), (8, Some(1_700_000_500)));
    // The album's own numbers, always zero, change nothing.
    library.apply(&batch).unwrap();
    library
        .apply_user_data(&[(album_id(1), UserData::default())])
        .unwrap();
    library
        .apply_user_data(&[(track_id(1), HEARD), (track_id(2), once)])
        .unwrap();
    assert_eq!(plays(), (8, Some(1_700_000_500)));

    let latest = Query {
        descending: true,
        ..by(Sort::LastPlayed)
    };
    let albums = library.albums(&latest, 0, 10).unwrap();
    assert_eq!(albums[0].id, album_id(1));

    library.remove(&[track_id(2)]).unwrap();
    assert_eq!(plays(), (7, HEARD.last_played));
}

#[test]
fn user_data_changes_alone_and_only_for_rows_that_exist() {
    let (_folder, library) = open();
    let batch = Batch {
        tracks: vec![track(1, "One", "x")],
        artists: vec![artist("x")],
        ..Batch::default()
    };
    library.apply(&batch).unwrap();
    let rows = [
        (track_id(1), HEARD),
        (artist_id("x"), HEARD),
        (track_id(9), HEARD),
    ];
    assert_eq!(library.apply_user_data(&rows).unwrap(), 2);
    assert_eq!(library.apply_user_data(&rows).unwrap(), 0);
    let expected = Track {
        user: HEARD,
        ..track(1, "One", "x")
    };
    assert_eq!(library.track(track_id(1)).unwrap(), Some(expected));

    let newer = Track {
        user: UserData::default(),
        ..track(1, "Renamed", "x")
    };
    library.apply(&of_tracks(vec![newer.clone()])).unwrap();
    assert_eq!(
        library.track(track_id(1)).unwrap(),
        Some(newer),
        "the newest write wins"
    );
}

#[test]
fn albums_learn_their_format_from_tracks_in_any_order() {
    let (_folder, library) = open();
    let hi_res = Filter {
        hi_res: true,
        ..Filter::default()
    };
    let albums = |filter: &Filter| library.count(Kind::Album, filter).unwrap();
    let on_album = |n, format| Track {
        album_id: Some(album_id(1)),
        format,
        ..track(n, "t", "x")
    };
    let studio = on_album(1, Some(flac(96_000, 24)));
    library
        .apply(&of_tracks(vec![studio.clone(), on_album(2, Some(mp3()))]))
        .unwrap();
    library
        .apply(&Batch {
            albums: vec![album(1, "a", "x"), album(2, "b", "x")],
            ..Batch::default()
        })
        .unwrap();
    assert_eq!(albums(&hi_res), 1);

    let moved = Track {
        album_id: Some(album_id(2)),
        ..studio
    };
    library.apply(&of_tracks(vec![moved])).unwrap();
    let query = Query {
        filter: hi_res.clone(),
        ..by(Sort::Name)
    };
    assert_eq!(library.albums(&query, 0, 9).unwrap()[0].title, "b");
    library.remove(&[track_id(1)]).unwrap();
    assert_eq!(albums(&hi_res), 0);
}

#[test]
fn playlists_keep_their_order_their_repeats_and_their_songs() {
    let (_folder, library) = open();
    let list = playlist(1, "Mix");
    let entries = [entry("a", 2), entry("b", 1), entry("c", 2), entry("d", 3)];
    // Songs, playlist and tracks can come in any order.
    library.set_playlist_entries(list.id, &entries).unwrap();
    let lists = |changed_at| Batch {
        playlists: vec![lyre_model::Playlist {
            changed_at,
            ..list.clone()
        }],
        ..Batch::default()
    };
    library.apply(&lists(None)).unwrap();
    library
        .apply(&of_tracks(vec![track(1, "One", "x"), track(2, "Two", "x")]))
        .unwrap();
    library.apply(&lists(Some(5))).unwrap();
    let names = || -> Vec<String> {
        let rows = library.playlist_entries(list.id).unwrap();
        rows.into_iter()
            .map(|(e, t)| format!("{} {}", e.entry_id, t.title))
            .collect()
    };
    assert_eq!(names(), ["a Two", "b One", "c Two"]);

    library.remove(&[track_id(2)]).unwrap();
    assert_eq!(names(), ["b One"]);
    library
        .apply(&of_tracks(vec![track(2, "Back", "x")]))
        .unwrap();
    assert_eq!(names(), ["a Back", "b One", "c Back"]);

    library
        .set_playlist_entries(list.id, &entries[1..2])
        .unwrap();
    assert_eq!(names(), ["b One"]);
    library.remove(&[list.id]).unwrap();
    library.apply(&lists(None)).unwrap();
    assert!(
        names().is_empty(),
        "a deleted playlist doesn't come back full"
    );
}

#[test]
fn reconcile_deletes_what_is_gone_but_not_most_of_a_library() {
    let (_folder, library) = open();
    let ids: Vec<ItemId> = (0..200).map(track_id).collect();
    let tracks = (0..200).map(|n| track(n, "t", "x")).collect();
    library.apply(&of_tracks(tracks)).unwrap();
    let count = || library.count(Kind::Track, &Filter::default()).unwrap();

    assert_eq!(
        library.reconcile(Kind::Track, &ids[..99], false).unwrap(),
        None
    );
    assert_eq!(library.reconcile(Kind::Track, &[], false).unwrap(), None);
    assert_eq!(count(), 200);
    assert_eq!(library.reconcile(Kind::Album, &[], false).unwrap(), Some(0));
    assert_eq!(
        library.reconcile(Kind::Track, &ids[..100], false).unwrap(),
        Some(100)
    );
    assert_eq!(
        library.reconcile(Kind::Track, &ids[50..], false).unwrap(),
        Some(50)
    );
    assert_eq!(count(), 50);
    assert_eq!(
        library.reconcile(Kind::Track, &[], false).unwrap(),
        Some(50),
        "small lists may empty"
    );
}

/// Everything a reader can ask for, as text.
fn everything(library: &Library) -> String {
    let mut out = String::new();
    let genre = |n: usize| Filter {
        genre: Some(format!("Genre {n}")),
        ..Filter::default()
    };
    let formats = Filter {
        lossless: true,
        years: Some((1980, 2020)),
        ..Filter::default()
    };
    let compilations = Filter {
        artist: Some(artist_id("Various Artists")),
        ..Filter::default()
    };
    for filter in [Filter::default(), genre(0), genre(1), formats, compilations] {
        for sort in [Sort::Name, Sort::Year, Sort::Added] {
            let query = Query {
                filter: filter.clone(),
                ..by(sort)
            };
            let tracks = library.tracks(&query, 0, 9999).unwrap();
            let lead = tracks.iter().map(|t| match sort {
                Sort::Name => t.title.clone(),
                Sort::Year => format!("{:?}", t.year),
                _ => t.added_at.to_string(),
            });
            out.push_str(&lead.collect::<Vec<_>>().join("\n"));
            // Rows that tie are in the order they were first seen.
            let mut rows: Vec<String> = tracks.iter().map(|t| format!("{t:?}")).collect();
            rows.extend(
                library
                    .albums(&query, 0, 9999)
                    .unwrap()
                    .iter()
                    .map(|r| format!("{r:?}")),
            );
            rows.extend(
                library
                    .artists(&query, 0, 9999)
                    .unwrap()
                    .iter()
                    .map(|r| format!("{r:?}")),
            );
            rows.sort();
            out.push_str(&rows.join("\n"));
        }
        for kind in [Kind::Track, Kind::Album, Kind::Artist] {
            out.push_str(&format!(
                "\n{:?}\n",
                library.sections(kind, &filter).unwrap()
            ));
        }
    }
    for text in ["a", "the love", "no", "sigur", "genre", "various night"] {
        let found = library.search(text, 9999).unwrap();
        let mut ids: Vec<ItemId> = found.tracks.iter().map(|t| t.id).collect();
        ids.extend(found.albums.iter().map(|a| a.id));
        ids.sort();
        out.push_str(&format!("{text} {ids:?}\n"));
    }
    out + &format!("{:?}", library.genres().unwrap())
}

#[test]
fn a_library_that_was_edited_equals_one_that_was_imported() {
    let before = synthetic(3_000, 400, 200);
    let mut after = synthetic(3_000, 400, 200);
    let mut rng = Rng(7);
    let donor = synthetic(5_000, 700, 200);
    let mut gone = Vec::new();
    after.tracks.retain(|t| {
        let keep = !rng.chance(10);
        gone.extend((!keep).then_some(t.id));
        keep
    });
    after.albums.retain(|a| {
        let keep = !rng.chance(5);
        gone.extend((!keep).then_some(a.id));
        keep
    });
    for track in &mut after.tracks {
        if rng.chance(30) {
            let id = track.id;
            *track = donor.tracks[3_000 + rng.below(2_000)].clone();
            track.id = id;
        }
    }
    for album in &mut after.albums {
        if rng.chance(30) {
            *album = Album {
                id: album.id,
                ..donor.albums[400 + rng.below(300)].clone()
            };
        }
    }

    let (_folder, edited) = open();
    import(&edited, &before, 1_000);
    assert_eq!(edited.remove(&gone).unwrap(), gone.len());
    import(&edited, &after, 300);
    let (_folder, fresh) = open();
    import(&fresh, &after, 1_000);
    let (edited, fresh) = (everything(&edited), everything(&fresh));
    let differs = edited.lines().zip(fresh.lines()).find(|(a, b)| a != b);
    assert_eq!(differs, None);
    assert_eq!(edited.len(), fresh.len());
}

#[test]
fn reads_go_on_during_writes_and_see_whole_batches() {
    let (_folder, library) = open();
    let batch = |round: u64| {
        let tracks = (0..400).map(|n| track(n, &format!("Round {round} song {n}"), "x"));
        of_tracks(tracks.collect())
    };
    library.apply(&batch(0)).unwrap();
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let tracks = library.tracks(&by(Sort::Name), 0, 1000).unwrap();
                    assert_eq!(tracks.len(), 400);
                    let round = |t: &Track| t.title.split(' ').nth(1).map(str::to_owned);
                    assert!(tracks.iter().all(|t| round(t) == round(&tracks[0])));
                    assert_eq!(library.search("round song 7", 1).unwrap().tracks.len(), 1);
                    library.state("x").unwrap();
                }
            });
        }
        for round in 1..30 {
            library.apply(&batch(round)).unwrap();
            library.set_state("x", "y").unwrap();
        }
        done.store(true, Ordering::Relaxed);
    });
}

#[test]
fn a_read_doesnt_wait_for_a_write_to_end() {
    let (folder, library) = open();
    library
        .apply(&of_tracks(vec![track(1, "One", "x")]))
        .unwrap();
    let writer = Connection::open(folder.path().join("library.db")).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let start = Instant::now();
    let tracks = library.tracks(&by(Sort::Name), 0, 10).unwrap();
    assert_eq!(titles(&tracks), ["One"]);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn album_pages_have_their_order_and_their_gain() {
    let (_folder, library) = open();
    let on = |n, title: &str, disc, number, gain_db, duration_ms| Track {
        album_id: Some(album_id(1)),
        disc,
        number,
        gain_db,
        duration_ms,
        ..track(n, title, "x")
    };
    let tracks = vec![
        on(1, "bonus", Some(2), Some(1), None, 60_000),
        on(2, "untagged", None, None, None, 60_000),
        on(3, "second", None, Some(2), Some(-10.0), 100_000),
        on(4, "first b", Some(1), Some(1), Some(0.0), 300_000),
        on(5, "first a", Some(1), Some(1), None, 60_000),
    ];
    library.apply(&of_tracks(tracks)).unwrap();
    let tracks = library.album_tracks(album_id(1)).unwrap();
    assert_eq!(
        titles(&tracks),
        ["first a", "first b", "second", "untagged", "bonus"]
    );

    // A quarter of the time at ten times the energy: 10·log10(0.75 + 2.5).
    let gain = library.album_gain_db(album_id(1)).unwrap().unwrap();
    assert!((gain + 5.1188).abs() < 0.001, "{gain}");
    let own = Album {
        gain_db: Some(-3.0),
        ..album(1, "a", "x")
    };
    library
        .apply(&Batch {
            albums: vec![own],
            ..Batch::default()
        })
        .unwrap();
    assert_eq!(library.album_gain_db(album_id(1)).unwrap(), Some(-3.0));
    assert_eq!(library.album_gain_db(album_id(2)).unwrap(), None);
}

#[test]
fn tracks_come_in_the_order_they_are_asked_for() {
    let (_folder, library) = open();
    library
        .apply(&of_tracks(vec![track(1, "One", "x"), track(2, "Two", "x")]))
        .unwrap();
    let asked = [track_id(2), track_id(9), track_id(1), track_id(2)];
    let tracks = library.tracks_by_id(&asked).unwrap();
    assert_eq!(titles(&tracks), ["Two", "One", "Two"]);
}

#[test]
fn the_log_stays_small_under_constant_reading() {
    let (folder, library) = open();
    let rows = synthetic(16_000, 2_000, 1_000);
    let log = folder.path().join("library.db-wal");
    let done = AtomicBool::new(false);
    let largest = thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    library.tracks(&by(Sort::Name), 0, 1000).unwrap();
                }
            });
        }
        let sizes = rows.tracks.chunks(500).map(|tracks| {
            library.apply(&of_tracks(tracks.to_vec())).unwrap();
            log.metadata().unwrap().len()
        });
        let largest = sizes.max().unwrap();
        done.store(true, Ordering::Relaxed);
        largest
    });
    assert!(largest < 80_000_000, "{largest}");
}
