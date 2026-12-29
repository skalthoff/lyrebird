//! What reaches the device, sample by sample.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

mod common;

use std::time::Duration;

use common::player::{Player, assert_exact, track};
use common::{files, fixture, full_scale, noise, tones};
use lyre_engine::sim::{BTD_700, HDB_630_USB};
use lyre_engine::{EngineConfig, EngineEvent, PlayState};
use lyre_signal::eq::{Band, BandKind, EqCurve};
use lyre_signal::{DeviceFormat, Fidelity, OutputMode};

const fn format(sample_rate: u32, bits: u8) -> DeviceFormat {
    DeviceFormat { sample_rate, bits }
}

fn loud_bass() -> EqCurve {
    EqCurve {
        preamp_db: -3.0,
        bands: vec![Band {
            kind: BandKind::LowShelf,
            hz: 105.0,
            gain_db: 6.0,
            q: 0.7,
        }],
    }
}

#[test]
fn lossless_files_reach_the_headphones_bit_for_bit() {
    for (rate, bits) in [(44_100, 16), (48_000, 24), (96_000, 24)] {
        let samples = full_scale(20_000, bits, rate);
        for (kind, bytes) in [
            ("wav", files::wav(&samples, rate, bits)),
            ("flac", files::flac(&samples, rate, bits)),
        ] {
            let player = Player::new(HDB_630_USB, EngineConfig::default());
            player.engine.play(track(1, bytes, kind));
            player.run_out();
            let recording = player.recording();
            assert_eq!(recording.format, format(rate, bits as u8), "{kind}");
            assert_exact(&recording, &samples, bits);
            let events = player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
            let plan = events.iter().find_map(|e| match e {
                EngineEvent::Started { plan, .. } => Some(*plan),
                _ => None,
            });
            assert_eq!(plan.unwrap().fidelity, Fidelity::BitExact);
            assert_eq!(player.story(), "S1 N1 E1 I");
            assert_eq!(player.engine.snapshot().underruns, 0);
        }
    }
}

#[test]
fn a_cut_between_two_files_cannot_be_heard_or_measured() {
    let whole = noise(12_000, 300);
    for kind in ["flac", "alac.m4a"] {
        let player = Player::new(HDB_630_USB, EngineConfig::default());
        player
            .engine
            .play(track(1, fixture(&format!("a.{kind}")), kind));
        player
            .engine
            .set_next(Some(track(2, fixture(&format!("b.{kind}")), kind)));
        player.run_out();
        assert_exact(&player.recording(), &whole, 16);
        player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
        assert_eq!(player.story(), "S1 N1 E1 S2 N2 E2 I", "{kind}");
    }
}

/// Two halves and the whole have to give the same samples, so the converter,
/// the equalizer, the limiter and the dither all ran on without noticing.
#[test]
fn a_cut_leaves_no_trace_through_the_whole_chain() {
    let whole = full_scale(36_000, 24, 7);
    let (first, second) = whole.split_at(2 * 23_337);
    for mode in [OutputMode::MatchSource, OutputMode::Fixed(48_000)] {
        let config = EngineConfig {
            mode,
            eq: loud_bass(),
            volume: 0.8,
            ..EngineConfig::default()
        };
        let one = Player::new(HDB_630_USB, config.clone());
        one.engine
            .play(track(1, files::flac(&whole, 44_100, 24), "flac"));
        one.run_out();
        let two = Player::new(HDB_630_USB, config);
        two.engine
            .play(track(1, files::flac(first, 44_100, 24), "flac"));
        two.engine
            .set_next(Some(track(2, files::flac(second, 44_100, 24), "flac")));
        two.run_out();
        let (one, two) = (one.recording(), two.recording());
        assert_ne!(one.format.sample_rate, 44_100);
        let last = one.samples.iter().rposition(|s| s.abs() > 1e-3).unwrap();
        let expected = 36_000 * one.format.sample_rate as usize / 44_100;
        assert!((last / 2).abs_diff(expected) < 200, "{last}");
        let differs = one
            .samples
            .iter()
            .zip(&two.samples)
            .position(|(a, b)| a != b);
        assert_eq!(differs, None, "{mode:?}");
    }
}

#[test]
fn lossy_halves_join_without_a_click_at_96_khz() {
    for (codec, rate) in [("mp3", 44_100u32), ("aac.m4a", 44_100), ("opus", 48_000)] {
        if codec == "opus" && !cfg!(feature = "opus") {
            continue;
        }
        let config = EngineConfig {
            mode: OutputMode::Fixed(96_000),
            ..EngineConfig::default()
        };
        let player = Player::new(HDB_630_USB, config);
        player
            .engine
            .play(track(1, fixture(&format!("a.{codec}")), codec));
        player
            .engine
            .set_next(Some(track(2, fixture(&format!("b.{codec}")), codec)));
        player.run_out();
        let got = player.recording().samples;
        let frames = (50_100u64 * 96_000).div_ceil(u64::from(rate)) as usize;
        assert!(
            got[2 * frames..].iter().all(|s| *s == 0.0),
            "{codec} is too long"
        );
        let last = got.iter().rposition(|s| s.abs() > 1e-4).unwrap() / 2;
        assert!(
            last + 20 > frames,
            "{codec} is too short: {last} of {frames}"
        );

        // The same tones, worked out at 96 kHz.
        let ideal: Vec<f64> = tones(frames, 96_000);
        let error = |from: usize, to: usize| {
            let scale = |frame: usize| 2 * (frame * 96_000 / rate as usize);
            let range = scale(from)..scale(to);
            let pairs = got[range.clone()].iter().zip(&ideal[range]);
            pairs
                .map(|(a, b)| (f64::from(*a) - b).abs())
                .fold(0.0, f64::max)
        };
        assert!(error(2_000, 18_000) < 0.02, "{codec}");
        assert!(error(24_000, 48_000) < 0.02, "{codec}");
        assert!(error(19_900, 20_200) < 0.2, "{codec} clicks");
    }
}

#[test]
fn a_change_of_format_waits_for_the_last_frame() {
    let cd = full_scale(9_000, 16, 1);
    let studio = full_scale(9_000, 24, 2);
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player
        .engine
        .play(track(1, files::flac(&cd, 44_100, 16), "flac"));
    player
        .engine
        .set_next(Some(track(2, files::wav(&studio, 96_000, 24), "wav")));
    player.run_out();
    let recordings = player.recordings();
    assert_eq!(recordings.len(), 2);
    assert_eq!(recordings[0].format, format(44_100, 16));
    assert_exact(&recordings[0], &cd, 16);
    assert_eq!(recordings[1].format, format(96_000, 24));
    assert_exact(&recordings[1], &studio, 24);
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 S2 N2 E2 I");
}

#[test]
fn a_fixed_rate_never_opens_the_device_again() {
    let config = EngineConfig {
        mode: OutputMode::Fixed(96_000),
        ..EngineConfig::default()
    };
    let player = Player::new(HDB_630_USB, config);
    let (cd, studio) = (full_scale(9_000, 16, 1), full_scale(9_000, 24, 2));
    player
        .engine
        .play(track(1, files::flac(&cd, 44_100, 16), "flac"));
    player
        .engine
        .set_next(Some(track(2, files::wav(&studio, 96_000, 24), "wav")));
    player.run_out();
    let recording = player.recording();
    assert_eq!(recording.format, format(96_000, 24));
    // The second track fits the device, so it arrives untouched right after
    // the converted first one.
    let boundary = 2 * (9_000 * 96_000usize).div_ceil(44_100);
    let got = common::player::integers(&recording.samples, 24);
    assert!(got[boundary..][..studio.len()] == studio);
    assert!(got[boundary + studio.len()..].iter().all(|s| *s == 0));
}

/// Plays a track with another one ready behind it, all of it in the buffer.
fn with_buffered_next(config: EngineConfig, first: &[i32], second: &[i32]) -> Player {
    let player = Player::new(BTD_700, config);
    player
        .engine
        .play(track(1, files::wav(first, 44_100, 16), "wav"));
    player
        .engine
        .set_next(Some(track(2, files::wav(second, 44_100, 16), "wav")));
    player.run(10 * 512);
    player
}

#[test]
fn a_replaced_next_track_is_never_heard() {
    let [one, two, three] = [1, 2, 3].map(|seed| full_scale(22_050, 16, seed));
    let player = with_buffered_next(EngineConfig::default(), &one, &two);
    let third = track(3, files::wav(&three, 44_100, 16), "wav");
    player.engine.set_next(Some(third));
    player.run_out();
    assert_exact(&player.recording(), &[&one[..], &three].concat(), 16);
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 S3 N3 E3 I");
    assert_eq!(player.engine.snapshot().underruns, 0);
}

#[test]
fn a_cleared_next_track_leaves_the_current_one_whole() {
    let [one, two] = [1, 2].map(|seed| full_scale(22_050, 16, seed));
    let player = with_buffered_next(EngineConfig::default(), &one, &two);
    player.engine.set_next(None);
    player.run_out();
    assert_exact(&player.recording(), &one, 16);
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 I");
}

#[test]
fn a_track_that_began_can_no_longer_be_replaced() {
    let [one, two, three] = [1, 2, 3].map(|seed| full_scale(11_025, 16, seed));
    let player = with_buffered_next(EngineConfig::default(), &one, &two);
    player.run(22 * 512 - 10 * 512);
    player
        .engine
        .set_next(Some(track(3, files::wav(&three, 44_100, 16), "wav")));
    player.run_out();
    assert_exact(&player.recording(), &[one, two, three].concat(), 16);
}

/// Replacing the next track goes back over samples that were finished before.
/// The result has to be what comes out when nothing was ever replaced, even
/// with a filter that rings on for a second.
#[test]
fn replacing_the_next_track_leaves_no_trace_in_the_chain() {
    let one = noise(55_000, 2_000);
    let [two, three] = [2, 3].map(|seed| noise(15_000 + seed, 2_000 * seed as i32));
    let mut eq = loud_bass();
    eq.bands.push(Band {
        kind: BandKind::Peak,
        hz: 30.0,
        gain_db: 6.0,
        q: 5.0,
    });
    let config = EngineConfig {
        mode: OutputMode::Fixed(48_000),
        eq,
        ..EngineConfig::default()
    };
    let replaced = with_buffered_next(config.clone(), &one, &two);
    let third = || track(3, files::wav(&three, 44_100, 16), "wav");
    replaced.engine.set_next(Some(third()));
    replaced.run_out();
    let direct = with_buffered_next(config, &one, &three);
    direct.run_out();
    let (replaced, direct) = (replaced.recording().samples, direct.recording().samples);
    let off = replaced.iter().zip(&direct).map(|(a, b)| (a - b).abs());
    // Only the dither differs: three steps of 24 bits.
    assert!(off.fold(0.0, f32::max) <= 3.0 / 8_388_608.0);
}

#[test]
fn a_late_next_track_still_joins() {
    let [one, two] = [1, 2].map(|seed| full_scale(22_050, 16, seed));
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player
        .engine
        .play(track(1, files::wav(&one, 44_100, 16), "wav"));
    // By now all of the first track is written, and its end was decided.
    player.run(35 * 512);
    player
        .engine
        .set_next(Some(track(2, files::wav(&two, 44_100, 16), "wav")));
    player.run_out();
    assert_exact(&player.recording(), &[one, two].concat(), 16);
}

#[test]
fn a_crossfade_keeps_the_power_and_ends_in_the_untouched_track() {
    // Quiet enough to leave the limiter alone.
    let [one, two] = [1, 2].map(|seed| full_scale(44_100, 14, seed));
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player
        .engine
        .play(track(1, files::wav(&one, 44_100, 16), "wav"));
    let mut next = track(2, files::wav(&two, 44_100, 16), "wav");
    next.fade_in = Duration::from_millis(500);
    player.engine.set_next(Some(next));
    player.run_out();
    let got = player.recording().samples;
    let fade = 22_050;
    let overlap = 44_100 - fade;
    let exact = |range: std::ops::Range<usize>, source: &[i32], from: usize| {
        let got = &got[2 * range.start..2 * range.end];
        let source = &source[2 * from..];
        got.iter()
            .zip(source)
            .all(|(a, b)| *a == *b as f32 / 32_768.0)
    };
    assert!(exact(0..overlap, &one, 0));
    assert!(exact(44_100..44_100 + overlap, &two, fade));
    assert!(got[2 * (44_100 + overlap)..].iter().all(|s| *s == 0.0));

    let power = |frames: std::ops::Range<usize>| {
        let part = &got[2 * frames.start..2 * frames.end];
        part.iter().map(|s| f64::from(s * s)).sum::<f64>() / part.len() as f64
    };
    let before = power(0..overlap);
    for part in 0..5 {
        let from = overlap + part * fade / 5;
        let ratio = power(from..from + fade / 5) / before;
        assert!((0.95..1.05).contains(&ratio), "part {part}: {ratio}");
    }
    player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    assert_eq!(player.story(), "S1 N1 E1 S2 N2 E2 I");
}

#[test]
fn a_next_track_replaced_during_the_wait_for_its_crossfade_is_never_heard() {
    let [one, two, three] = [1, 2, 3].map(|seed| full_scale(44_100, 16, seed));
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    player
        .engine
        .play(track(1, files::wav(&one, 44_100, 16), "wav"));
    let mut next = track(2, files::wav(&two, 44_100, 16), "wav");
    next.fade_in = Duration::from_millis(500);
    player.engine.set_next(Some(next));
    player.run(20 * 512);
    player
        .engine
        .set_next(Some(track(3, files::wav(&three, 44_100, 16), "wav")));
    player.run_out();
    assert_exact(&player.recording(), &[one, three].concat(), 16);
}

#[test]
fn the_device_opens_with_state_changes_in_order() {
    let player = Player::new(HDB_630_USB, EngineConfig::default());
    let samples = full_scale(20_000, 16, 1);
    player
        .engine
        .play(track(1, files::wav(&samples, 44_100, 16), "wav"));
    player.run_out();
    let events = player.wait_for(|e| matches!(e, EngineEvent::Idle { .. }));
    let states: Vec<PlayState> = events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::StateChanged(state) => Some(*state),
            _ => None,
        })
        .collect();
    use PlayState::*;
    assert_eq!(states, [Buffering, Playing, Stopped]);
}
