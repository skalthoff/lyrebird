//! The local library against a server that changes, forgets and fails.

#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use common::{App, FakePlaylist, FakeTrack, app, playlist_id, samples, track_id, wav};
use lyre_core::{Event, SyncPhase};
use lyre_library::{Filter, Kind};

fn count(app: &App) -> u64 {
    app.core
        .library()
        .unwrap()
        .count(Kind::Track, &Filter::default())
        .unwrap()
}

fn passes(app: &App) -> usize {
    app.events
        .0
        .lock()
        .iter()
        .filter(|e| **e == Event::Sync(SyncPhase::UpToDate))
        .count()
}

fn track(number: u8) -> FakeTrack {
    FakeTrack {
        number,
        album: 1,
        file: wav(&samples(number, 100)),
        frames: 100,
        gain_db: None,
    }
}

#[test]
fn a_new_track_arrives_and_only_the_change_is_fetched() {
    let app = app(&[(1, 100), (1, 100)]);
    assert_eq!(count(&app), 2);
    {
        let mut shelf = app.server.shelf.lock();
        shelf.tracks.push(track(3));
        shelf.changed.push(track_id(3));
        shelf.requests.clear();
    }
    app.core.refresh().unwrap();
    app.until("the track arrives", || count(&app) == 3);
}

/// v1 dropped a refresh that was asked for just as another one finished.
#[test]
fn a_refresh_asked_for_during_a_pass_is_never_lost() {
    let app = app(&[(1, 100), (1, 100)]);
    let refreshed = Arc::new(AtomicU32::new(0));
    *app.server.hook.lock() = Some(Box::new({
        let (core, server, refreshed) = (
            Arc::downgrade(&app.core),
            Arc::downgrade(&app.server),
            refreshed.clone(),
        );
        move |request| {
            // The delta for tracks has been asked for; the answer won't have
            // what is added now.
            if request.contains("MinDateLastSavedForUser")
                && refreshed.fetch_add(1, Ordering::SeqCst) == 0
            {
                let server = server.upgrade().unwrap();
                let mut shelf = server.shelf.lock();
                shelf.tracks.push(track(3));
                shelf.changed.push(track_id(3));
                drop(shelf);
                core.upgrade().unwrap().refresh().unwrap();
            }
        }
    }));
    app.core.refresh().unwrap();
    app.until("the track arrives", || count(&app) == 3);
}

#[test]
fn a_deleted_track_leaves_at_the_next_daily_pass() {
    let mut app = app(&[(1, 100), (1, 100), (1, 100)]);
    app.server.shelf.lock().tracks.remove(0);
    app.core
        .library()
        .unwrap()
        .set_state("sync.reconciled_at", "0")
        .unwrap();
    app.restart();
    app.until("the track is gone", || count(&app) == 2);
    assert!(
        app.core
            .library()
            .unwrap()
            .track(track_id(1))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_favourite_set_offline_shows_at_once_and_is_never_undone_by_a_sync() {
    let app = app(&[(1, 100)]);
    app.server.online.store(false, Ordering::SeqCst);
    app.core.set_favorite(track_id(1), true).unwrap();
    let favorite = || {
        app.core
            .library()
            .unwrap()
            .track(track_id(1))
            .unwrap()
            .unwrap()
            .user
            .favorite
    };
    assert!(favorite());

    // The server still says "not a favourite" when the sync asks first.
    app.server.shelf.lock().changed.push(track_id(1));
    let before = passes(&app);
    app.server.online.store(true, Ordering::SeqCst);
    app.core.refresh().unwrap();
    app.until("a pass is done", || {
        assert!(favorite(), "the sync undid the listener's choice");
        passes(&app) > before
    });
    app.until("the server knows", || {
        app.server
            .shelf
            .lock()
            .favorites
            .get(&track_id(1).to_string())
            == Some(&true)
    });
    assert!(favorite());
}

#[test]
fn an_import_cut_short_is_finished_later() {
    let app = app(&[(1, 100), (1, 100)]);
    let library = app.core.library().unwrap();
    library.set_state("sync.imported_at", "0").unwrap();
    library.remove(&[track_id(2)]).unwrap();
    app.server.online.store(false, Ordering::SeqCst);
    app.core.refresh().unwrap();
    app.until("it notices", || {
        matches!(app.core.sync_phase(), SyncPhase::Offline { .. })
    });
    assert_eq!(count(&app), 1, "the library still works");
    app.server.online.store(true, Ordering::SeqCst);
    app.core.refresh().unwrap();
    app.until("the import is done", || count(&app) == 2);
}

#[test]
fn an_up_to_date_library_is_left_alone() {
    let app = app(&[(1, 100)]);
    std::thread::sleep(Duration::from_millis(100));
    let before = app.server.shelf.lock().requests.len();
    std::thread::sleep(Duration::from_millis(500));
    let after = app.server.shelf.lock().requests.clone();
    let polling: Vec<_> = after[before..]
        .iter()
        .filter(|r| !r.contains("socket"))
        .collect();
    assert!(polling.is_empty(), "{polling:?}");
}

fn playlist(app: &App) -> Option<(String, usize)> {
    let library = app.core.library().unwrap();
    let found = library.playlists().unwrap().into_iter().next()?;
    let songs = library.playlist_entries(found.id).unwrap();
    Some((found.name, songs.len()))
}

fn list(name: &str, changed: u8, tracks: &[u8]) -> FakePlaylist {
    FakePlaylist {
        number: 1,
        name: name.into(),
        changed,
        tracks: tracks.to_vec(),
    }
}

#[test]
fn playlists_follow_their_songs_and_their_names() {
    let app = app(&[(1, 100), (1, 100)]);
    app.server.shelf.lock().playlists = vec![list("Mix", 1, &[1])];
    app.core.refresh().unwrap();
    app.until("the playlist arrives", || {
        playlist(&app) == Some(("Mix".into(), 1))
    });

    // A new name doesn't move the date, and the songs aren't fetched again.
    app.server.shelf.lock().playlists[0].name = "Evening".into();
    app.server.shelf.lock().requests.clear();
    app.core.refresh().unwrap();
    app.until("the new name arrives", || {
        playlist(&app) == Some(("Evening".into(), 1))
    });
    let songs = format!("/Playlists/{}/Items", playlist_id(1));
    let asked = app.server.shelf.lock().requests.clone();
    assert!(!asked.iter().any(|r| r.contains(&songs)), "{asked:?}");

    app.server.shelf.lock().playlists = vec![list("Evening", 2, &[2, 1])];
    app.core.refresh().unwrap();
    app.until("the new song arrives", || {
        playlist(&app) == Some(("Evening".into(), 2))
    });
}

#[test]
fn a_playlist_whose_songs_failed_to_arrive_gets_them_later() {
    let app = app(&[(1, 100)]);
    // The songs of a playlist of another number are never found.
    let songs = format!("/Playlists/{}/Items", playlist_id(1));
    app.server.shelf.lock().playlists = vec![list("Mix", 1, &[1])];
    *app.server.hook.lock() = Some(Box::new({
        let server = Arc::downgrade(&app.server);
        move |request| {
            let server = server.upgrade().unwrap();
            server
                .online
                .store(!request.contains(&songs), Ordering::SeqCst);
        }
    }));
    app.core.refresh().unwrap();
    app.until("the songs can't be had", || {
        matches!(app.core.sync_phase(), SyncPhase::Offline { .. })
    });
    *app.server.hook.lock() = None;
    app.server.online.store(true, Ordering::SeqCst);
    app.core.refresh().unwrap();
    app.until("the songs arrive", || {
        playlist(&app) == Some(("Mix".into(), 1))
    });
}

#[test]
fn a_track_that_slips_between_two_pages_of_an_import_is_found() {
    let app = app(&[(1, 100)]);
    app.server.shelf.lock().more = (0..2500).collect();
    let library = app.core.library().unwrap();
    library.set_state("sync.imported_at", "0").unwrap();
    let removed = AtomicU32::new(0);
    *app.server.hook.lock() = Some(Box::new({
        let server = Arc::downgrade(&app.server);
        move |request| {
            let second = request.contains("IncludeItemTypes=Audio&")
                && request.contains("StartIndex=1000")
                && request.contains("Limit=1000");
            if second && removed.fetch_add(1, Ordering::SeqCst) == 0 {
                server.upgrade().unwrap().shelf.lock().more.remove(0);
            }
        }
    }));
    let before = passes(&app);
    app.core.refresh().unwrap();
    app.until("the import is done", || passes(&app) > before);
    // The one that was removed meanwhile may stay until the next daily pass.
    let missing = 2500u64.saturating_sub(count(&app));
    assert_eq!(missing, 0, "{missing} tracks slipped through");
}

#[test]
fn most_of_a_library_is_only_removed_when_the_server_says_so_twice() {
    let mut app = app(&[(1, 100)]);
    app.server.shelf.lock().more = (0..200).collect();
    let daily = |app: &mut App| {
        let library = app.core.library().unwrap();
        library.set_state("sync.reconciled_at", "0").unwrap();
        let before = passes(app);
        app.restart();
        app.until("the daily pass is done", || passes(app) > before);
    };
    let imported = app.core.library().unwrap();
    imported.set_state("sync.imported_at", "0").unwrap();
    daily(&mut app);
    assert_eq!(count(&app), 201);

    app.server.shelf.lock().more.truncate(10);
    daily(&mut app);
    assert_eq!(count(&app), 201, "once can be a mistake");
    daily(&mut app);
    assert_eq!(count(&app), 11);
}

#[test]
fn a_favourite_is_not_lost_to_something_that_only_poses_as_the_server() {
    let app = app(&[(1, 100)]);
    app.server.impostor.store(true, Ordering::SeqCst);
    app.core.set_favorite(track_id(1), true).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    app.server.impostor.store(false, Ordering::SeqCst);
    app.until("the server hears of it", || {
        let shelf = app.server.shelf.lock();
        shelf.favorites.get(&track_id(1).to_string()) == Some(&true)
    });
}

#[test]
fn a_page_from_before_a_favourite_was_confirmed_does_not_undo_it() {
    let app = app(&[(1, 100)]);
    app.server.shelf.lock().changed.push(track_id(1));
    let once = AtomicU32::new(0);
    // The delta for tracks is made up before the server hears of the heart,
    // and arrives after it has confirmed it.
    let delta = "IncludeItemTypes=Audio&";
    *app.server.slow.lock() = Some((delta.into(), Duration::from_millis(500)));
    *app.server.hook.lock() = Some(Box::new({
        let core = Arc::downgrade(&app.core);
        move |request| {
            if request.contains(delta) && once.fetch_add(1, Ordering::SeqCst) == 0 {
                let core = core.upgrade().unwrap();
                core.set_favorite(track_id(1), true).unwrap();
            }
        }
    }));
    let before = passes(&app);
    app.core.refresh().unwrap();
    let favorite = || {
        let track = app.core.library().unwrap().track(track_id(1)).unwrap();
        track.unwrap().user.favorite
    };
    app.until("the heart is on", favorite);
    app.until("the pass is done", || {
        assert!(favorite(), "the pass undid the listener's choice");
        passes(&app) > before
    });
    assert!(favorite());
}
