//! The queue, the engine, the cache and the reports, working together.

#![allow(clippy::unwrap_used)]

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{
    App, RAMP, RATE, album_id, app, assert_same, headphones, samples, speakers, track_id, wav,
};
use lyre_core::Repeat;
use lyre_core::core::Source;
use lyre_core::player::{Command, Verdict};
use lyre_core::settings::LoudnessMode;
use lyre_engine::PlayState;
use lyre_model::ItemId;

fn play(app: &App, tracks: &[u8]) {
    let tracks = tracks.iter().map(|&n| track_id(n)).collect();
    app.core
        .command(Command::Play {
            tracks,
            start: 0,
            shuffle: Some(false),
        })
        .unwrap();
}

fn stopped(app: &App) -> bool {
    app.playback().state == PlayState::Stopped
}

fn heard(tracks: &[(u8, usize)]) -> Vec<i16> {
    tracks
        .iter()
        .flat_map(|&(n, frames)| samples(n, frames))
        .collect()
}

const PLAYING: &str = "/Sessions/Playing";
const STOPPED: &str = "/Sessions/Playing/Stopped";
const OFFLINE: &str = "/Sessions/Playing/Offline";

#[test]
fn an_album_reaches_the_headphones_sample_for_sample() {
    let album = [(1, 30_000), (1, 44_100), (1, 20_001)];
    let app = app(&album);
    let tracks = app
        .runtime
        .block_on(app.core.resolve(Source::Album(album_id(1))))
        .unwrap();
    assert_eq!(tracks, [1, 2, 3].map(track_id));
    app.core
        .command(Command::Play {
            tracks,
            start: 0,
            shuffle: None,
        })
        .unwrap();

    app.play_until("the first track plays", || {
        app.playback().state == PlayState::Playing
    });
    let path = app.core.signal_path().expect("something is playing");
    assert_eq!(path.verdict, Verdict::BitExact);
    assert_eq!(
        path.device,
        Some(headphones()),
        "the headphones are chosen over the default"
    );

    app.play_until("the album ends", || stopped(&app));
    assert_same(
        &app.heard(),
        &heard(&[(1, 30_000), (2, 44_100), (3, 20_001)]),
    );
    assert_eq!(app.failures(), Vec::<String>::new());

    app.until("every listen is reported", || app.posts(STOPPED).len() == 3);
    let started = app.posts(PLAYING);
    let ids: Vec<_> = started
        .iter()
        .map(|b| b["ItemId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, [1, 2, 3].map(|n| track_id(n).to_string()));
    let mut sessions: Vec<_> = started
        .iter()
        .map(|b| b["PlaySessionId"].to_string())
        .collect();
    sessions.sort();
    sessions.dedup();
    assert_eq!(sessions.len(), 3, "each listen has its own session");
}

#[test]
fn play_next_replaces_a_follower_that_was_already_prepared() {
    let app = app(&[(1, 60_000), (1, 10_000), (2, 10_000)]);
    play(&app, &[1, 2]);
    app.play_until("track 1 plays", || {
        app.playback().state == PlayState::Playing
    });
    app.until("track 2 is prepared", || {
        app.server
            .shelf
            .lock()
            .requests
            .iter()
            .filter(|r| r.contains("/stream"))
            .count()
            >= 2
    });
    app.core
        .command(Command::PlayNext(vec![track_id(3)]))
        .unwrap();
    app.until("the queue shows it", || {
        app.core.queue(0, 10).unwrap().total == 3
    });
    app.play_until("the queue ends", || stopped(&app));
    assert_same(
        &app.heard(),
        &heard(&[(1, 60_000), (3, 10_000), (2, 10_000)]),
    );
}

#[test]
fn removing_the_prepared_follower_ends_the_queue() {
    let app = app(&[(1, 60_000), (1, 10_000)]);
    play(&app, &[1, 2]);
    app.play_until("track 1 plays", || {
        app.playback().state == PlayState::Playing
    });
    app.core.command(Command::ClearUpcoming).unwrap();
    app.until("the queue is shorter", || {
        app.core.queue(0, 10).unwrap().total == 1
    });
    app.play_until("the queue ends", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(1, 60_000)]));
}

#[test]
fn skipping_fast_lands_on_the_last_one_asked_for() {
    let app = app(&[
        (1, 20_000),
        (1, 20_000),
        (1, 20_000),
        (1, 20_000),
        (1, 20_000),
    ]);
    play(&app, &[1, 2, 3, 4, 5]);
    for _ in 0..3 {
        app.core.command(Command::Next).unwrap();
    }
    app.play_until("track 4 plays", || {
        app.now() == Some(track_id(4)) && app.playback().state == PlayState::Playing
    });
    app.play_until("the queue ends", || stopped(&app));
    let heard_all = app.heard();
    assert!(heard_all.ends_with(&heard(&[(4, 20_000), (5, 20_000)])));
}

#[test]
fn a_missing_file_is_named_and_passed_over() {
    let app = app(&[(1, 10_000), (1, 10_000), (1, 10_000)]);
    app.server.shelf.lock().tracks.remove(1);
    play(&app, &[1, 2, 3]);
    app.play_until("the queue ends", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(1, 10_000), (3, 10_000)]));
    assert_eq!(app.failures().len(), 1);
    assert!(
        app.failures()[0].contains("Track 2"),
        "{:?}",
        app.failures()
    );
}

#[test]
fn a_damaged_file_is_named_and_passed_over() {
    let app = app(&[(1, 10_000), (1, 10_000), (1, 10_000)]);
    app.server.shelf.lock().tracks[1].file = b"this is not music".repeat(100);
    play(&app, &[1, 2, 3]);
    app.play_until("the queue ends", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(1, 10_000), (3, 10_000)]));
    assert!(
        app.failures()[0].contains("Track 2"),
        "{:?}",
        app.failures()
    );
}

#[test]
fn a_queue_that_cannot_play_stops_instead_of_spinning() {
    let app = app(&[(1, 1000), (1, 1000)]);
    app.server.shelf.lock().tracks.clear();
    app.core.command(Command::Repeat(Repeat::All)).unwrap();
    play(&app, &[1, 2]);
    app.play_until("it gives up", || {
        !app.failures().is_empty() && stopped(&app)
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(app.failures().len() <= 5, "{:?}", app.failures());
}

#[test]
fn a_kept_track_plays_offline_and_the_listen_arrives_later_once() {
    let app = app(&[(1, 44_100)]);
    play(&app, &[1]);
    app.play_until("it was heard once", || stopped(&app));
    app.until("the first listen is reported", || {
        app.posts(STOPPED).len() == 1
    });

    app.server.online.store(false, Ordering::SeqCst);
    app.forget();
    play(&app, &[1]);
    app.play_until("it starts", || app.playback().state == PlayState::Playing);
    app.play_until("it was heard again", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(1, 44_100)]));
    assert_eq!(app.posts(PLAYING).len(), 1);

    app.server.online.store(true, Ordering::SeqCst);
    app.until("the offline listen arrives", || {
        app.posts(OFFLINE).len() == 1
    });
    let listen = &app.posts(OFFLINE)[0];
    assert_eq!(listen["ItemId"], track_id(1).to_string());
    // The simulated headphones play faster than time passes, and a listen is
    // never reported as longer than the time it took.
    let time = |key: &str| {
        listen[key]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap()
    };
    let elapsed = time("StoppedAt").as_millisecond() - time("StartedAt").as_millisecond();
    assert_eq!(listen["ListenedTicks"], elapsed.min(1000) * 10_000);
    assert_eq!(listen["PositionTicks"], 10_000_000);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!((app.posts(PLAYING).len(), app.posts(OFFLINE).len()), (1, 1));
}

#[test]
fn unplugging_the_headphones_pauses_and_never_moves_to_the_speakers() {
    let app = app(&[(1, 200_000)]);
    play(&app, &[1]);
    app.play_until("it plays", || {
        app.playback().position > Duration::from_millis(500)
    });
    app.sim.unplug(&headphones().id);
    app.play_until("it pauses", || app.playback().state == PlayState::Paused);
    let at = app.playback().position;
    app.sim.run(20_000, 512);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(app.playback().state, PlayState::Paused);
    assert_eq!(app.playback().position, at);
    assert!(
        app.sim
            .recordings()
            .iter()
            .all(|r| r.device == headphones().id)
    );
}

#[test]
fn the_queue_and_place_survive_a_restart() {
    let mut app = app(&[(1, 44_100), (1, 88_200), (1, 10_000)]);
    play(&app, &[1, 2, 3]);
    app.play_until("track 2 is under way", || {
        app.now() == Some(track_id(2)) && app.playback().position > Duration::from_millis(700)
    });
    app.core.command(Command::Pause).unwrap();
    app.until("it pauses", || app.playback().state == PlayState::Paused);
    let at = app.playback().position;

    app.restart();
    app.until("the track is back", || app.now() == Some(track_id(2)));
    assert_eq!(
        app.playback().state,
        PlayState::Paused,
        "it must not start by itself"
    );
    assert_eq!(app.playback().position.as_millis(), at.as_millis());
    assert_eq!(app.core.queue(0, 10).unwrap().total, 3);

    app.forget();
    app.core.command(Command::Resume).unwrap();
    app.play_until("the queue ends", || stopped(&app));
    let rest = heard(&[(2, 88_200), (3, 10_000)]);
    let skipped = at.as_millis() as usize * RATE as usize / 1000 * 2;
    let all = app.heard();
    let begin = rest.len() - all.len();
    assert!(begin.abs_diff(skipped) <= 100, "{begin} is not {skipped}");
    assert_same(&all[RAMP..], &rest[begin + RAMP..]);
}

#[test]
fn repeat_one_is_gapless_and_counts_each_listen() {
    let app = app(&[(1, 10_000), (1, 10_000)]);
    app.core.command(Command::Repeat(Repeat::One)).unwrap();
    play(&app, &[1, 2]);
    app.play_until("it was played three times", || {
        app.posts(PLAYING).len() >= 3
    });
    let expected = heard(&[(1, 10_000), (1, 10_000)]);
    assert!(app.heard().starts_with(&expected));
    assert_eq!(app.now(), Some(track_id(1)));
}

#[test]
fn changing_loudness_keeps_the_place_and_the_listen() {
    let app = app(&[(1, 300_000)]);
    app.server.shelf.lock().tracks[0].gain_db = Some(-6.0);
    play(&app, &[1]);
    app.play_until("it is under way", || {
        app.playback().position > Duration::from_secs(1)
    });
    let before = app.playback().position;
    let mut settings = app.core.settings();
    settings.loudness = LoudnessMode::Track;
    app.core.set_settings(settings).unwrap();
    app.play_until("it goes on", || {
        app.playback().state == PlayState::Playing
            && app.playback().position > before + Duration::from_millis(300)
    });
    assert!(app.playback().position < before + Duration::from_secs(4));
    app.play_until("it ends", || stopped(&app));
    app.until("the listen ends", || app.posts(STOPPED).len() == 1);
    assert_eq!(app.posts(PLAYING).len(), 1);
}

#[test]
fn seeking_and_pausing_before_the_track_has_loaded_are_kept() {
    let app = app(&[(1, 200_000)]);
    play(&app, &[1]);
    app.core
        .command(Command::Seek(Duration::from_secs(2)))
        .unwrap();
    app.core.command(Command::Pause).unwrap();
    app.play_until("it settles", || app.playback().state == PlayState::Paused);
    app.sim.run(50_000, 512);
    assert!(app.heard().is_empty(), "a paused track makes no sound");
    assert_eq!(app.playback().position.as_secs(), 2);
    app.core.command(Command::Resume).unwrap();
    app.play_until("it ends", || stopped(&app));
    let all = app.heard();
    let expected = &samples(1, 200_000)[2 * 2 * RATE as usize..];
    assert_eq!(all.len(), expected.len());
    assert_same(&all[RAMP..], &expected[RAMP..]);
}

#[test]
fn shuffle_plays_everything_once() {
    let tracks = [(1u8, 2000usize); 12];
    let app = app(&tracks);
    let all: Vec<ItemId> = (1..=12).map(track_id).collect();
    app.core
        .command(Command::Play {
            tracks: all.clone(),
            start: 5,
            shuffle: Some(true),
        })
        .unwrap();
    app.play_until("the first one plays", || app.now().is_some());
    assert_eq!(
        app.now(),
        Some(track_id(6)),
        "the track that was clicked comes first"
    );
    app.play_until("the queue ends", || stopped(&app));
    app.until("every listen is reported", || {
        app.posts(PLAYING).len() == 12
    });
    let order: Vec<String> = app
        .posts(PLAYING)
        .iter()
        .map(|b| b["ItemId"].as_str().unwrap().into())
        .collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        all.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    assert_ne!(order[1..], sorted[1..]);
}

/// A real device's latency is never zero: the listener still hears one track
/// when the first frame of the next one reaches the device.
const LATENCY: u32 = 4000;

#[test]
fn after_a_gapless_join_everything_shown_belongs_to_the_new_track() {
    let app = app(&[(1, 44_100), (1, 88_200)]);
    app.sim.set_latency(LATENCY);
    play(&app, &[1, 2]);
    app.play_until("track 1 is nearly over", || {
        app.playback().position > Duration::from_millis(800)
    });
    app.play_until("track 2 begins", || app.now() == Some(track_id(2)));
    let playback = app.playback();
    assert_eq!(playback.duration, Duration::from_secs(2));
    assert!(
        playback.position < Duration::from_millis(100),
        "{playback:?}"
    );
    app.until("the listen is reported", || app.posts(PLAYING).len() == 2);
    assert_eq!(app.posts(PLAYING)[1]["PositionTicks"], 0);
}

#[test]
fn offline_listens_count_every_track_of_a_gapless_album() {
    let app = app(&[(1, 44_100), (1, 30_000), (1, 30_000)]);
    app.sim.set_latency(LATENCY);
    play(&app, &[1, 2, 3]);
    app.play_until("it was heard once", || stopped(&app));
    app.until("that is reported", || app.posts(STOPPED).len() == 3);

    app.server.online.store(false, Ordering::SeqCst);
    play(&app, &[1, 2, 3]);
    app.play_until("it starts", || app.playback().state == PlayState::Playing);
    app.play_until("it was heard again", || stopped(&app));
    app.server.online.store(true, Ordering::SeqCst);
    app.until("all three arrive", || app.posts(OFFLINE).len() == 3);
    for listen in app.posts(OFFLINE) {
        assert!(listen["ListenedTicks"].as_i64().unwrap() > 0, "{listen}");
    }
}

/// Answers for one track take this long.
fn slow(app: &App, track: u8, delay: Duration) {
    let file = format!("{}/stream", track_id(track));
    *app.server.slow.lock() = Some((file, delay));
}

#[test]
fn a_slow_track_is_waited_for_and_not_overtaken_by_the_one_after_it() {
    let app = app(&[(1, 30_000), (1, 30_000), (1, 30_000)]);
    // Track 3 is in the cache already.
    play(&app, &[3]);
    app.play_until("track 3 was heard", || stopped(&app));
    app.forget();
    slow(&app, 2, Duration::from_millis(600));
    play(&app, &[2, 3]);
    app.play_until("track 2 plays", || {
        app.now() == Some(track_id(2)) && app.playback().state == PlayState::Playing
    });
    app.play_until("the queue ends", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(2, 30_000), (3, 30_000)]));
}

#[test]
fn a_late_follower_is_the_track_on_screen_while_it_loads() {
    let app = app(&[(1, 10_000), (1, 10_000)]);
    slow(&app, 2, Duration::from_millis(800));
    play(&app, &[1, 2]);
    app.play_until("track 1 is over and track 2 is late", || {
        app.now() == Some(track_id(2)) && app.playback().state == PlayState::Buffering
    });
    // It is the current row now, so this doesn't take it away.
    app.core.command(Command::ClearUpcoming).unwrap();
    app.play_until("the queue ends", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(1, 10_000), (2, 10_000)]));
}

#[test]
fn a_file_that_breaks_off_is_followed_by_the_next_one_once() {
    let app = app(&[(1, 60_000), (1, 30_000)]);
    // The header promises more than there is.
    app.server.shelf.lock().tracks[0]
        .file
        .truncate(44 + 4 * 40_000);
    play(&app, &[1, 2]);
    app.play_until("the queue ends", || stopped(&app));
    let all = app.heard();
    assert_same(&all[all.len() - 60_000..], &heard(&[(2, 30_000)]));
    assert!(all.len() <= 2 * 70_000, "track 2 was started twice");
    app.until("both listens end", || app.posts(STOPPED).len() == 2);
    assert_eq!(app.posts(PLAYING).len(), 2);
}

#[test]
fn a_repeated_album_of_broken_files_gives_up() {
    let app = app(&[(1, 1000), (1, 1000)]);
    for track in &mut app.server.shelf.lock().tracks {
        track.file = b"this is not music".repeat(100);
    }
    app.core.command(Command::Repeat(Repeat::All)).unwrap();
    play(&app, &[1, 2]);
    app.play_until("it gives up", || {
        !app.failures().is_empty() && stopped(&app)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(app.failures().len() <= 6, "{:?}", app.failures());
    assert!(stopped(&app));
}

#[test]
fn a_loudness_change_while_paused_keeps_the_listen_going() {
    let app = app(&[(1, 88_200)]);
    app.server.shelf.lock().tracks[0].gain_db = Some(-6.0);
    play(&app, &[1]);
    app.play_until("it is under way", || {
        app.playback().position > Duration::from_millis(300)
    });
    app.core.command(Command::Pause).unwrap();
    let paused = |on: bool| {
        let progress = app.posts("/Sessions/Playing/Progress");
        progress.last().is_some_and(|p| p["IsPaused"] == on)
    };
    app.until("the pause is reported", || paused(true));
    for loudness in [LoudnessMode::Track, LoudnessMode::Off] {
        let mut settings = app.core.settings();
        settings.loudness = loudness;
        app.core.set_settings(settings).unwrap();
    }
    app.core.command(Command::Resume).unwrap();
    app.until("going on is reported", || paused(false));
    app.play_until("it ends", || stopped(&app));
    app.until("the listen ends", || app.posts(STOPPED).len() == 1);
    assert_eq!(app.posts(PLAYING).len(), 1);
    // Loudness is off again, so the rest is the file's own samples.
    let all = app.heard();
    assert!(all.ends_with(&samples(1, 88_200)[2 * 40_000..]));
}

#[test]
fn unplugging_the_headphones_while_a_track_loads_pauses() {
    let app = app(&[(1, 100_000), (1, 30_000)]);
    slow(&app, 2, Duration::from_millis(900));
    play(&app, &[1, 2]);
    app.play_until("track 1 plays", || {
        app.playback().state == PlayState::Playing
    });
    app.core.command(Command::Next).unwrap();
    app.until("track 2 is wanted", || app.now() == Some(track_id(2)));
    std::thread::sleep(Duration::from_millis(300));
    app.sim.unplug(&headphones().id);
    app.play_until("it pauses", || app.playback().state == PlayState::Paused);
    std::thread::sleep(Duration::from_millis(900));
    app.sim.run(20_000, 512);
    assert_eq!(app.playback().state, PlayState::Paused);
    let on_speakers = |r: &lyre_engine::sim::Recording| r.device == speakers().id;
    assert!(!app.sim.recordings().iter().any(on_speakers));
}

#[test]
fn removing_the_playing_track_and_quitting_comes_back_with_the_next_one() {
    let mut app = app(&[(1, 10_000), (1, 88_200), (1, 10_000)]);
    play(&app, &[1, 2, 3]);
    app.play_until("track 2 is under way", || {
        app.now() == Some(track_id(2)) && app.playback().position > Duration::from_millis(300)
    });
    let row = app.playback().now.unwrap().row;
    app.core.command(Command::Remove(vec![row])).unwrap();
    app.until("it is gone", || app.core.queue(0, 10).unwrap().total == 2);
    app.restart();
    app.until("the queue is back", || app.playback().now.is_some());
    assert_eq!(app.now(), Some(track_id(3)));
    assert_eq!(app.playback().position, Duration::ZERO);
}

#[test]
fn a_removed_track_is_let_go_when_it_ends() {
    let app = app(&[(1, 30_000), (1, 10_000)]);
    play(&app, &[1]);
    app.play_until("it plays", || app.playback().state == PlayState::Playing);
    let row = app.playback().now.unwrap().row;
    app.core.command(Command::Remove(vec![row])).unwrap();
    app.play_until("it ends", || app.playback().now.is_none());
    app.forget();
    app.core
        .command(Command::Append(vec![track_id(2)]))
        .unwrap();
    app.until("the new one is ready", || app.now() == Some(track_id(2)));
    app.core.command(Command::Resume).unwrap();
    app.play_until("it plays", || app.playback().state == PlayState::Playing);
    app.play_until("the queue ends", || stopped(&app));
    assert_same(&app.heard(), &heard(&[(2, 10_000)]));
}

#[test]
fn shuffle_and_the_order_to_go_back_to_survive_a_restart() {
    let mut app = app(&[(1u8, 20_000usize); 12]);
    let all: Vec<ItemId> = (1..=12).map(track_id).collect();
    app.core
        .command(Command::Play {
            tracks: all.clone(),
            start: 5,
            shuffle: Some(true),
        })
        .unwrap();
    app.play_until("it plays", || app.now().is_some());
    let order = |app: &App| -> Vec<ItemId> {
        let rows = app.core.queue(0, 20).unwrap().rows;
        rows.into_iter().map(|(row, _)| row.track).collect()
    };
    let shuffled = order(&app);
    assert_ne!(shuffled, all);
    app.restart();
    app.until("the queue is back", || app.playback().now.is_some());
    assert!(app.playback().shuffle);
    assert_eq!(order(&app), shuffled);
    app.core.command(Command::Shuffle(false)).unwrap();
    app.until("the album's order is back", || order(&app) == all);
    assert_eq!(app.now(), Some(track_id(6)));
}

/// A better rip under the same id. The first one is on the disk already.
#[test]
fn a_track_whose_file_was_replaced_plays_the_new_one() {
    let app = app(&[(1, 30_000)]);
    play(&app, &[1]);
    app.until("it starts", || !stopped(&app));
    app.play_until("it ends", || stopped(&app));
    let cache = app.core.cache().unwrap();
    app.until("the file is kept", || cache.contains(track_id(1)));

    let new = samples(9, 40_000);
    {
        let mut shelf = app.server.shelf.lock();
        shelf.tracks[0].file = wav(&new);
        shelf.tracks[0].frames = 40_000;
        shelf.changed.push(track_id(1));
    }
    app.core.refresh().unwrap();
    app.until("the old file goes", || !cache.contains(track_id(1)));
    app.forget();
    play(&app, &[1]);
    app.until("it starts", || {
        app.now() == Some(track_id(1)) && !stopped(&app)
    });
    app.play_until("it ends", || stopped(&app));
    assert_same(&app.heard(), &new);
}

#[test]
fn seeking_while_paused_shows_the_new_place_at_once() {
    let app = app(&[(1, 200_000)]);
    play(&app, &[1]);
    app.play_until("it plays", || {
        app.playback().position > Duration::from_millis(500)
    });
    app.core.command(Command::Pause).unwrap();
    app.until("it pauses", || app.playback().state == PlayState::Paused);
    let to = Duration::from_secs(3);
    app.core.command(Command::Seek(to)).unwrap();
    app.until("it shows the place", || app.playback().position == to);
    app.core.command(Command::Resume).unwrap();
    app.play_until("it goes on from there", || {
        app.playback().state == PlayState::Playing && app.playback().position > to
    });
}

#[test]
fn a_heart_shows_on_the_track_that_plays_and_on_the_one_after_it() {
    let app = app(&[(1, 30_000), (1, 30_000)]);
    play(&app, &[1, 2]);
    app.play_until("track 1 plays", || {
        app.playback().state == PlayState::Playing
    });
    let heart = || app.playback().now.is_some_and(|n| n.track.user.favorite);
    assert!(!heart());
    app.core.set_favorite(track_id(1), true).unwrap();
    app.until("the heart is on", heart);
    app.core.set_favorite(track_id(1), false).unwrap();
    app.until("the heart is off", || !heart());
    app.core.set_favorite(track_id(2), true).unwrap();
    app.play_until("track 2 plays", || app.now() == Some(track_id(2)));
    assert!(heart());
}

#[test]
fn what_was_clicked_plays_even_if_the_list_moved_or_the_answer_is_late() {
    let app = app(&[(1, 5000), (1, 5000), (1, 5000)]);
    let list = |n: &[u8]| Source::Tracks(n.iter().map(|&n| track_id(n)).collect());
    let ask = |source, start, track| {
        let asked = app.core.play(source, start, track, None);
        app.runtime.block_on(asked)
    };
    // The list was [2, 3] when it was drawn, and track 3 was clicked.
    ask(list(&[1, 2, 3]), 1, Some(track_id(3))).unwrap();
    app.until("track 3 is wanted", || app.now() == Some(track_id(3)));
    assert!(ask(list(&[1, 2]), 1, Some(track_id(3))).is_err());

    // A mix that is slow to come loses to what was asked for after it.
    let delay = Duration::from_millis(400);
    *app.server.slow.lock() = Some(("InstantMix".into(), delay));
    let mix = app.core.play(Source::Mix(track_id(1)), 0, None, None);
    let mix = async { mix.await.is_ok() };
    let album = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        app.core.play(list(&[2]), 0, None, None).await.unwrap();
    };
    app.runtime.block_on(async { tokio::join!(mix, album) });
    app.until("track 2 is wanted", || app.now() == Some(track_id(2)));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(app.now(), Some(track_id(2)));
}
