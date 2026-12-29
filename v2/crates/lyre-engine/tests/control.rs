//! Commands, positions, devices and slow sources.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::player::{BLOCK, Player, assert_exact, device, integers, load, track};
use common::{Tap, files, full_scale};
use lyre_engine::sim::{BTD_700, HDB_630_USB, Recording, SimBackend};
use lyre_engine::{
    DeviceError, DeviceId, EngineConfig, EngineEvent, EntryId, PlayState, Snapshot, TrackLoad,
};
use lyre_signal::eq::EqCurve;
use lyre_signal::{DeviceFormat, Fidelity, OutputMode, OutputPlan};

const CD: u32 = 44_100;
/// 5 ms at 44.1 kHz.
const RAMP: usize = 221;

fn cd(entry: u64, samples: &[i32]) -> TrackLoad {
    track(entry, files::wav(samples, CD, 16), "wav")
}

fn frames(count: u64, rate: u32) -> Duration {
    Duration::from_nanos(count * 1_000_000_000 / u64::from(rate))
}

/// The recording as frames of integers, with the silent ones left out.
fn sounding(recording: &Recording) -> Vec<[i32; 2]> {
    let scale = f32::from(i16::MAX) + 1.0;
    let frames = recording.samples.chunks_exact(2);
    frames
        .map(|f| [(f[0] * scale).round() as i32, (f[1] * scale).round() as i32])
        .filter(|f| *f != [0, 0])
        .collect()
}

/// Splits what was heard into stretches that match `source` exactly and
/// returns them as ranges of source frames.
fn stretches(heard: &[[i32; 2]], source: &[i32]) -> Vec<std::ops::Range<usize>> {
    let place: std::collections::HashMap<[i32; 2], usize> = source
        .chunks_exact(2)
        .enumerate()
        .map(|(n, f)| ([f[0], f[1]], n))
        .collect();
    let mut found: Vec<std::ops::Range<usize>> = Vec::new();
    for frame in heard {
        let Some(&n) = place.get(frame) else {
            continue;
        };
        match found.last_mut() {
            Some(last) if last.end == n => last.end += 1,
            _ => found.push(n..n + 1),
        }
    }
    // Ramped frames can look like any other by chance, but not many in a row.
    found.retain(|range| range.len() > 8);
    found
}

/// The largest step between neighbouring samples of one channel.
fn largest_step(samples: &[f32]) -> f32 {
    let steps = samples.iter().zip(samples.iter().skip(2));
    steps.map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
}

/// A low, loud tone: any cut in it shows as a step far larger than its own.
fn tone(count: usize, rate: u32) -> Vec<i32> {
    let step = 2.0 * std::f64::consts::PI * 100.0 / f64::from(rate);
    (0..count)
        .flat_map(|n| [(20_000.0 * (step * n as f64 + 1.0).sin()) as i32; 2])
        .collect()
}

#[test]
fn pause_and_resume_lose_nothing() {
    let samples = full_scale(40_000, 16, 1);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(cd(1, &samples));
    player.run(10 * BLOCK);
    player.engine.pause();
    player.run(20 * BLOCK);
    player.wait_for_state(PlayState::Paused);
    let paused = player.engine.snapshot();
    let after_pause = player.recording().samples.len();
    player.run(20 * BLOCK);
    assert_eq!(player.recording().samples.len(), after_pause);
    assert_eq!(player.engine.snapshot(), paused);

    player.engine.resume();
    player.run_out();
    let recording = player.recording();
    let heard = sounding(&recording);
    // Every frame came once; only the ramps are quieter.
    assert!(heard.len().abs_diff(40_000) < 8, "{}", heard.len());
    let exact = stretches(&heard, &samples);
    let [before, after] = &exact[..] else {
        panic!("{exact:?}");
    };
    assert_eq!((before.start, after.end), (0, 40_000));
    let ramps = after.start - before.end;
    assert!((2 * RAMP - 20..2 * RAMP + 20).contains(&ramps), "{ramps}");
    let at = paused.position.as_secs_f64() * f64::from(CD);
    assert!((before.end as f64..after.start as f64).contains(&at));
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 I");
}

#[test]
fn pause_seek_and_stop_do_not_click() {
    let samples = tone(60_000, CD);
    let own_step = largest_step(
        &samples
            .iter()
            .map(|s| *s as f32 / 32_768.0)
            .collect::<Vec<_>>(),
    );
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(cd(1, &samples));
    player.run(7 * BLOCK);
    player.engine.pause();
    player.run(4 * BLOCK);
    player.engine.resume();
    player.run(7 * BLOCK);
    player.engine.seek(Duration::from_millis(700));
    player.run(7 * BLOCK);
    player.engine.stop();
    player.run(4 * BLOCK);
    assert_eq!(player.engine.snapshot(), Snapshot::default());
    // A seek past the end stops playback as well.
    player.engine.play(cd(2, &samples));
    player.run(7 * BLOCK);
    player.engine.seek(Duration::from_secs(60));
    player.run_out();
    let recordings = player.recordings();
    assert_eq!(recordings.len(), 2);
    for recording in recordings {
        // The very first sample starts at full level, on purpose.
        let step = largest_step(&recording.samples);
        assert!(step < own_step + 1.0 / RAMP as f32, "a step of {step}");
        assert!(recording.samples.ends_with(&[0.0, 0.0]));
    }
}

#[test]
fn a_seek_goes_on_from_the_exact_frame() {
    let samples = full_scale(60_000, 16, 1);
    for goal in [45_000, 100, 0] {
        let player = Player::new(HDB_630_USB, EngineConfig::default());
        player
            .engine
            .play(track(1, files::flac(&samples, CD, 16), "flac"));
        player.run(10 * BLOCK);
        player.engine.seek(frames(goal, CD));
        player.run_out();
        let exact = stretches(&sounding(&player.recording()), &samples);
        let last = exact.last().unwrap();
        assert_eq!(last.end, 60_000);
        // From the middle it fades in; from the top it is exact at once.
        let ramp = if goal == 0 { 0 } else { RAMP };
        assert!(last.start.abs_diff(goal as usize + ramp) <= 10, "{exact:?}");
        assert_eq!(exact[0].start, 0);
        assert!(exact[0].end < 14 * BLOCK, "{exact:?}");
        assert_eq!(exact.len(), 2, "{exact:?}");
        player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
        assert_eq!(player.story(), "S1 N1 E1 I");
    }
}

#[test]
fn a_seek_shows_at_once_and_works_while_paused() {
    let samples = full_scale(60_000, 16, 1);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(cd(1, &samples));
    player.run(10 * BLOCK);
    player.engine.pause();
    player.run(10 * BLOCK);
    let goal = frames(44_100, CD);
    player.engine.seek(goal);
    player.run(BLOCK);
    let shown = player.engine.snapshot();
    assert_eq!((shown.position, shown.state), (goal, PlayState::Paused));
    player.engine.resume();
    player.run_out();
    let exact = stretches(&sounding(&player.recording()), &samples);
    assert_eq!(exact.last().unwrap().end, 60_000);
    assert!(exact.last().unwrap().start.abs_diff(44_100 + RAMP) < 10);
}

#[test]
fn a_seek_past_the_end_finishes_the_track() {
    let [one, two] = [1, 2].map(|seed| full_scale(30_000, 16, seed));
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(cd(1, &one));
    player.engine.set_next(Some(cd(2, &two)));
    player.run(4 * BLOCK);
    player.engine.seek(Duration::from_secs(600));
    player.run_out();
    let heard = sounding(&player.recording());
    assert_eq!(stretches(&heard, &two), std::slice::from_ref(&(0..30_000)));
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 S2 N2 E2 I");
}

#[test]
fn what_was_decoded_before_a_seek_is_never_heard() {
    let samples = full_scale(60_000, 16, 1);
    let (tap, source) = Tap::new(files::flac(&samples, CD, 16), 150_000);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.sim.set_patience(Duration::from_millis(100));
    player.engine.play(load(1, source, "flac"));
    player.run(4 * BLOCK);
    // The decoder is in the middle of a batch when the seek comes.
    while !tap.is_waiting() {
        std::thread::sleep(Duration::from_millis(1));
    }
    player.engine.seek(frames(9_000, CD));
    player.wait_for_state(PlayState::Buffering);
    tap.open();
    player.run_out();
    let exact = stretches(&sounding(&player.recording()), &samples);
    let [before, after] = &exact[..] else {
        panic!("{exact:?}");
    };
    assert!(before.start == 0 && before.end < 6 * BLOCK, "{exact:?}");
    assert!(after.start.abs_diff(9_000 + RAMP) <= 10, "{exact:?}");
    assert_eq!(after.end, 60_000);
}

#[test]
fn a_new_play_in_another_format_lets_the_old_one_fade_out() {
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(cd(1, &tone(60_000, CD)));
    player.run(10 * BLOCK);
    let other = files::wav(&tone(20_000, 48_000), 48_000, 16);
    player.engine.play(track(2, other, "wav"));
    player.run_out();
    let [first, second] = &player.recordings()[..] else {
        panic!("the device should have been opened twice");
    };
    assert_eq!(second.format.sample_rate, 48_000);
    let own = largest_step(
        &tone(1_000, CD)
            .iter()
            .map(|s| *s as f32 / 32_768.0)
            .collect::<Vec<_>>(),
    );
    assert!(largest_step(&first.samples) < own + 1.0 / RAMP as f32);
    assert!(first.samples.ends_with(&[0.0, 0.0]));
}

#[test]
fn the_last_of_many_plays_wins() {
    let tracks: Vec<Vec<i32>> = (0..8).map(|seed| full_scale(24_000, 16, seed)).collect();
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    for (entry, samples) in tracks.iter().enumerate() {
        player.engine.play(cd(entry as u64, samples));
        // Some get as far as the device, others don't even open.
        player.run([0, 3, 0, 0, 9, 1, 0, 0][entry] * BLOCK);
    }
    player.run_out();
    let recording = player.recording();
    let heard = sounding(&recording);
    let last = heard.len() - 24_000;
    let expected: Vec<[i32; 2]> = tracks[7].chunks(2).map(|f| [f[0], f[1]]).collect();
    assert!(heard[last..] == expected);
    for (entry, samples) in tracks.iter().enumerate().take(7) {
        let stale = stretches(&heard, samples);
        let allowed = [0, 3, 0, 0, 9, 1, 0, 0][entry] * BLOCK + 2 * RAMP;
        assert!(
            stale.iter().map(|r| r.len()).sum::<usize>() <= allowed,
            "{entry}: {stale:?}"
        );
        assert!(stale.first().is_none_or(|r| r.start == 0));
    }
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 X1 S4 N4 X4 S5 N5 X5 S7 N7 E7 I");
}

#[test]
fn play_does_not_wait_for_a_stalled_read() {
    let [one, two] = [1, 2].map(|seed| full_scale(30_000, 16, seed));
    let (tap, stalled) = Tap::new(files::wav(&one, CD, 16), 40_000);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(load(1, stalled, "wav"));
    while !tap.is_waiting() {
        std::thread::yield_now();
    }
    player.engine.play(cd(2, &two));
    player.run_out();
    assert!(tap.is_waiting());
    assert_exact(&player.recording(), &two, 16);
    tap.fail();
}

#[test]
fn a_stalled_source_buffers_and_goes_on_cleanly() {
    let samples = full_scale(60_000, 16, 1);
    let (tap, source) = Tap::new(files::wav(&samples, CD, 16), 150_000);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.sim.set_patience(Duration::from_millis(100));
    player.engine.play(load(1, source, "wav"));
    player.run(100 * BLOCK);
    player.wait_for_state(PlayState::Buffering);
    let stuck = player.engine.snapshot();
    assert_eq!(stuck.underruns, 1);
    player.run(100 * BLOCK);
    assert_eq!(player.engine.snapshot(), stuck);

    tap.open();
    player.run_out();
    let heard = sounding(&player.recording());
    assert!(heard.len().abs_diff(60_000) < 8, "{}", heard.len());
    let exact = stretches(&heard, &samples);
    assert_eq!(exact.len(), 2, "{exact:?}");
    let ramps = exact[1].start - exact[0].end;
    assert!(ramps < 2 * RAMP + 20, "{ramps}");
    let at = stuck.position.as_secs_f64() * f64::from(CD);
    assert!((exact[0].end as f64..exact[1].start as f64).contains(&at));
    assert_eq!(player.engine.snapshot().underruns, 1);
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 I");
}

#[test]
fn new_volumes_during_a_stall_do_not_keep_the_rest_from_playing() {
    // Quiet enough to leave the limiter alone.
    let samples = full_scale(200_000, 14, 1);
    let (tap, source) = Tap::new(files::wav(&samples, CD, 16), 150_000);
    let at_volume = |volume| EngineConfig {
        volume,
        ..EngineConfig::default()
    };
    let player = Player::new(BTD_700, at_volume(0.5));
    player.sim.set_patience(Duration::from_millis(100));
    player.engine.play(load(1, source, "wav"));
    player.run(100 * BLOCK);
    player.wait_for_state(PlayState::Buffering);
    for volume in [0.6, 0.7, 0.8] {
        player.engine.configure(at_volume(volume));
        player.run(BLOCK);
    }
    tap.open();
    player.sim.set_patience(Duration::from_secs(2));
    player.run_out();
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    let heard = player.recording().samples;
    let end = heard.iter().rposition(|s| *s != 0.0).unwrap() + 1;
    let expected = samples[400_000 - 20_000..].iter();
    let expected = expected.map(|s| *s as f32 / 32_768.0 * 0.8);
    let off = heard[end - 20_000..end].iter().zip(expected);
    assert!(off.fold(0.0, |most, (a, b)| (a - b).abs().max(most)) < 1e-6);
}

#[test]
fn a_source_that_breaks_plays_what_it_had_and_reports_it() {
    let [one, two] = [1, 2].map(|seed| full_scale(60_000, 16, seed));
    let (tap, source) = Tap::new(files::wav(&one, CD, 16), 150_000);
    tap.fail();
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(load(1, source, "wav"));
    player.engine.set_next(Some(cd(2, &two)));
    player.run_out();
    let heard = sounding(&player.recording());
    let first = stretches(&heard, &one);
    assert_eq!((first.len(), first[0].start), (1, 0));
    assert_eq!(stretches(&heard, &two), std::slice::from_ref(&(0..60_000)));
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 F1 X1 S2 N2 E2 I");
}

#[test]
fn a_next_track_that_fails_does_not_disturb_the_current_one() {
    let samples = full_scale(30_000, 16, 1);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(cd(1, &samples));
    player.run(4 * BLOCK);
    player
        .engine
        .set_next(Some(track(2, b"not audio at all".repeat(9), "flac")));
    player.wait_for(|e| matches!(e, EngineEvent::TrackFailed { .. }));
    player.run_out();
    assert_exact(&player.recording(), &samples, 16);
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 F2 E1 I");
}

#[test]
fn a_track_that_cannot_open_is_reported_and_ends_playback() {
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player
        .engine
        .play(track(1, b"not audio at all".repeat(9), "flac"));
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "F1 I");
    assert_eq!(player.engine.snapshot(), Snapshot::default());
    assert!(player.recordings().is_empty());
}

/// Position, entry and state for every frame count, with frames still inside
/// the device and a converter in the way.
#[test]
fn the_position_is_what_the_listener_hears() {
    const LATENCY: usize = 3_000;
    let [one, two] = [1, 2].map(|seed| full_scale(30_000, 16, seed));
    let sim = SimBackend::new(vec![device("headphones", HDB_630_USB)]);
    sim.set_latency(LATENCY as u32);
    let config = EngineConfig {
        mode: OutputMode::Fixed(96_000),
        ..EngineConfig::default()
    };
    let player = Player::with(sim, config);
    player.engine.play(cd(1, &one));
    player.engine.set_next(Some(cd(2, &two)));
    let boundary = (30_000 * 96_000usize).div_ceil(44_100);
    let mut taken = 0;
    while taken < 2 * boundary - BLOCK {
        player.run(BLOCK);
        taken += BLOCK;
        let heard = taken.saturating_sub(LATENCY);
        let (entry, inside) = match heard.checked_sub(boundary) {
            None => (1, heard),
            Some(inside) => (2, inside),
        };
        let shown = player.engine.snapshot();
        assert_eq!(shown.entry, Some(EntryId(entry)), "after {taken}");
        let off = shown.position.as_secs_f64() - inside as f64 / 96_000.0;
        assert!(off.abs() <= 1.0 / 44_100.0, "{off} s off after {taken}");
        assert_eq!(shown.duration, Some(frames(30_000, CD)));
        assert_eq!(shown.plan.map(|p| p.fidelity), Some(Fidelity::Resampled));
    }
    player.run_out();
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    // Played out: nothing that was still inside the device was cut off.
    let recorded = player.recording().samples.len() / 2;
    assert!(recorded >= 2 * boundary + LATENCY, "{recorded}");
}

fn two_devices() -> Arc<SimBackend> {
    SimBackend::new(vec![
        device("headphones", HDB_630_USB),
        device("speakers", BTD_700),
    ])
}

fn id(name: &str) -> DeviceId {
    DeviceId(name.into())
}

#[test]
fn a_lost_device_pauses_and_never_moves_the_music_by_itself() {
    let samples = full_scale(40_000, 16, 1);
    // What the lost device still held was never heard.
    const LATENCY: usize = 1_000;
    let left_at = 10 * BLOCK - LATENCY;
    // Following the default, and set to this device.
    for chosen in [None, Some(id("headphones"))] {
        let config = EngineConfig {
            device: chosen.clone(),
            ..EngineConfig::default()
        };
        let sim = two_devices();
        sim.set_latency(LATENCY as u32);
        let player = Player::with(sim, config);
        player.engine.play(cd(1, &samples));
        player.run(10 * BLOCK);
        player.sim.unplug(&id("headphones"));
        player.wait_for(|e| matches!(e, EngineEvent::StateChanged(PlayState::Paused)));
        player.run(10 * BLOCK);
        let gone = EngineEvent::DeviceFailed(DeviceError::Gone);
        let events: Vec<String> = player.events().iter().map(|e| format!("{e:?}")).collect();
        let failures = events.iter().filter(|e| **e == format!("{gone:?}")).count();
        assert_eq!(failures, 1, "{events:?}");
        assert_eq!(player.recordings().len(), 1);
        let shown = player.engine.snapshot();
        assert_eq!(shown.state, PlayState::Paused);
        assert_eq!(shown.position, frames(left_at as u64, CD));

        player.engine.resume();
        if chosen.is_some() {
            // Still set to a device that isn't there.
            while player
                .events()
                .iter()
                .filter(|e| matches!(e, EngineEvent::DeviceFailed(_)))
                .count()
                < 2
            {
                std::thread::yield_now();
            }
            assert_eq!(player.recordings().len(), 1);
            player.sim.plug_in(device("headphones", HDB_630_USB));
            player.engine.resume();
        }
        player.run_out();
        let recordings = player.recordings();
        assert_eq!(recordings.len(), 2);
        let name = if chosen.is_some() {
            "headphones"
        } else {
            "speakers"
        };
        assert_eq!(recordings[1].device, id(name));
        let exact = stretches(&sounding(&recordings[1]), &samples);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].end, 40_000);
        assert!(exact[0].start.abs_diff(left_at + RAMP) < 10, "{exact:?}");
    }
}

#[test]
fn a_new_default_takes_the_music_along() {
    let samples = full_scale(60_000, 16, 1);
    let player = Player::with(two_devices(), EngineConfig::default());
    player.engine.play(cd(1, &samples));
    player.run(10 * BLOCK);
    player.sim.set_default(&id("speakers"));
    player.run_out();
    let recordings = player.recordings();
    assert_eq!(recordings.len(), 2);
    assert_eq!(recordings[1].device, id("speakers"));
    let before = stretches(&sounding(&recordings[0]), &samples);
    let after = stretches(&sounding(&recordings[1]), &samples);
    assert_eq!((before[0].start, after[0].end), (0, 60_000));
    assert!(after[0].start - before[0].end < 2 * RAMP + 20);
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 I");
}

fn started_plan(player: &Player) -> OutputPlan {
    let events = player.wait_for(|e| matches!(e, EngineEvent::Started { .. }));
    let plan = events.iter().find_map(|e| match e {
        EngineEvent::Started { plan, .. } => Some(*plan),
        _ => None,
    });
    plan.unwrap()
}

#[test]
fn a_refused_format_is_tried_twice_before_another_is_used() {
    let samples = full_scale(20_000, 16, 1);
    let cd_format = DeviceFormat {
        sample_rate: CD,
        bits: 16,
    };
    let once = Player::new(HDB_630_USB, EngineConfig::default());
    once.sim.refuse(cd_format, 1);
    once.engine.play(cd(1, &samples));
    once.run_out();
    assert_exact(&once.recording(), &samples, 16);

    let never = Player::new(HDB_630_USB, EngineConfig::default());
    never.sim.refuse(cd_format, 2);
    never.engine.play(cd(1, &samples));
    // The next one doesn't try again, so it joins.
    never.engine.set_next(Some(cd(2, &samples)));
    never.run_out();
    let used = never.recording().format;
    assert_eq!((used.sample_rate, used.bits), (96_000, 24));
    let plan = started_plan(&never);
    assert_eq!((plan.device, plan.fidelity), (used, Fidelity::Resampled));

    let none = Player::new(&[cd_format], EngineConfig::default());
    none.sim.refuse(cd_format, 2);
    none.engine.play(cd(1, &samples));
    let failed = |e: &EngineEvent| {
        matches!(
            e,
            EngineEvent::DeviceFailed(DeviceError::FormatRefused(CD, 16))
        )
    };
    none.wait_for(failed);
    none.wait_for_state(PlayState::Paused);
}

#[test]
fn a_new_volume_is_heard_within_100_ms_and_without_a_gap() {
    let samples = tone(100_000, CD);
    let player = Player::new(
        BTD_700,
        EngineConfig {
            volume: 0.5,
            ..EngineConfig::default()
        },
    );
    player.engine.play(cd(1, &samples));
    player.run(20 * BLOCK);
    let before = player.recording().samples.len() / 2;
    // As a slider sends them, faster than each can take effect.
    for volume in [0.6, 0.7, 0.8, 0.9] {
        player.engine.configure(EngineConfig {
            volume,
            ..EngineConfig::default()
        });
    }
    player.run_out();
    let got = player.recording().samples;
    let ideal = |sample: usize| samples[sample] as f32 / 32_768.0;
    let follows = |frames: std::ops::Range<usize>, volume: f32| {
        (2 * frames.start..2 * frames.end).all(|i| (got[i] - volume * ideal(i)).abs() < 1e-3)
    };
    assert!(follows(0..before, 0.5));
    assert!(follows(before + CD as usize / 10..100_000, 0.9));
    // In between it only moves from one to the other.
    let own = largest_step(
        &samples
            .iter()
            .map(|s| *s as f32 / 32_768.0)
            .collect::<Vec<_>>(),
    );
    assert!(largest_step(&got[2..200_000]) < own + 0.01);
    assert_eq!(player.engine.snapshot().underruns, 0);
}

#[test]
fn a_new_volume_and_a_new_next_track_close_to_a_join_do_not_click() {
    // Whole cycles, so that the tracks join smoothly.
    let samples = tone(CD as usize, CD);
    let at = |volume| EngineConfig {
        volume,
        ..EngineConfig::default()
    };
    let own = largest_step(
        &samples
            .iter()
            .map(|s| *s as f32 / 32_768.0)
            .collect::<Vec<_>>(),
    );
    // The join comes before, during and after the change of volume.
    for left in [1_000, 1_800, 2_000, 3_000] {
        let player = Player::new(BTD_700, at(0.8));
        player.engine.play(cd(1, &samples));
        player.engine.set_next(Some(cd(2, &samples)));
        player.run(CD as usize - left);
        player.engine.configure(at(0.2));
        player.run(BLOCK / 4);
        player.engine.set_next(Some(cd(3, &samples)));
        player.run_out();
        let got = player.recording().samples;
        let whole = 4 * CD as usize;
        let step = largest_step(&got[..whole]);
        assert!(
            step < own + 0.005,
            "a step of {step} with {left} frames left"
        );
        let late = CD as usize * 3 / 2..CD as usize * 2;
        let follows =
            |n: usize| (got[2 * n] - 0.2 * samples[2 * n - whole / 2] as f32 / 32_768.0).abs();
        let wrong = late.clone().find(|n| follows(*n) >= 1e-3);
        assert_eq!(wrong, None, "still the old volume with {left} frames left");
    }
}

#[test]
fn a_new_curve_opens_the_device_again_only_if_the_format_changes() {
    let samples = tone(60_000, CD);
    let curve = EqCurve {
        preamp_db: -6.0,
        bands: Vec::new(),
    };
    // The dongle has 44.1 kHz at 24 bits, the cable only at 16.
    for (formats, bits, streams) in [(BTD_700, 24, 1), (BTD_700, 16, 2), (HDB_630_USB, 16, 2)] {
        let player = Player::new(formats, EngineConfig::default());
        player
            .engine
            .play(track(1, files::wav(&samples, CD, bits), "wav"));
        player.run(10 * BLOCK);
        let position = player.engine.snapshot().position;
        player.engine.configure(EngineConfig {
            eq: curve.clone(),
            ..EngineConfig::default()
        });
        player.run(4 * BLOCK);
        let shown = player.engine.snapshot();
        assert!(shown.position >= position);
        assert!(shown.position < position + Duration::from_millis(80));
        assert_ne!(shown.plan.map(|p| p.fidelity), Some(Fidelity::BitExact));
        assert_eq!(player.recordings().len(), streams);
        // Another curve changes nothing about the format.
        let softer = EqCurve {
            preamp_db: -9.0,
            bands: Vec::new(),
        };
        player.engine.configure(EngineConfig {
            eq: softer,
            ..EngineConfig::default()
        });
        player.run_out();
        assert_eq!(player.recordings().len(), streams);
        player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
        assert_eq!(player.story(), "S1 N1 E1 I");
    }
}

#[test]
fn the_next_track_is_asked_for_once_20_seconds_before_the_end() {
    // A slow device keeps 25 seconds small.
    let slow = [DeviceFormat {
        sample_rate: 8_000,
        bits: 16,
    }];
    let samples = full_scale(25 * 8_000, 16, 1);
    for skip_the_rest in [false, true] {
        let player = Player::new(&slow, EngineConfig::default());
        player
            .engine
            .play(track(1, files::wav(&samples, 8_000, 16), "wav"));
        player.run(4 * 8_000);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(player.story(), "S1");
        if skip_the_rest {
            player.engine.seek(Duration::from_secs(25));
        } else {
            player.run(2 * 8_000);
            player.wait_for(|e| matches!(e, EngineEvent::NextNeeded { .. }));
        }
        player.run_out();
        player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
        assert_eq!(player.story(), "S1 N1 E1 I");
    }
}

#[test]
fn a_file_shorter_than_it_says_still_asks_for_the_next_track() {
    let mut bytes = files::flac(&full_scale(60_000, 16, 1), CD, 16);
    // The header promises a minute: 36 bits from the middle of byte 21 on.
    bytes[22..26].copy_from_slice(&(60 * CD).to_be_bytes());
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player.engine.play(track(1, bytes, "flac"));
    player.run_out();
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 F1 X1 I");
}

#[test]
fn nothing_wakes_the_worker_while_nothing_plays() {
    let samples = full_scale(60_000, 16, 1);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    let assert_asleep = |when: &str| {
        std::thread::sleep(Duration::from_millis(100));
        let before = player.engine.wake_ups();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(player.engine.wake_ups(), before, "{when}");
    };
    assert_asleep("at first");
    player.engine.play(cd(1, &samples));
    player.run(10 * BLOCK);
    player.engine.pause();
    player.run(4 * BLOCK);
    assert_asleep("paused");
    player.engine.resume();
    player.run(4 * BLOCK);
    player.engine.stop();
    player.run(4 * BLOCK);
    assert_asleep("stopped");
}

#[test]
fn dropping_the_engine_releases_the_device() {
    let samples = full_scale(60_000, 16, 1);
    let sim = two_devices();
    for _ in 0..2 {
        // A stream that was left open would make the second engine fail.
        let player = Player::with(Arc::clone(&sim), EngineConfig::default());
        player.engine.play(cd(1, &samples));
        player.run(4 * BLOCK);
        let start = &integers(&sim.recordings().last().unwrap().samples, 16)[..4 * BLOCK];
        assert!(*start == samples[..4 * BLOCK]);
    }
}
