//! Random commands in random order. Every sample names its track and its frame
//! number, so whatever reaches the device can be traced back.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use common::player::{Player, device, load};
use common::{Tap, files};
use lyre_engine::sim::{BTD_700, HDB_630_USB, SimBackend};
use lyre_engine::{DeviceId, EngineConfig, EngineEvent, PlayState, TrackLoad};
use lyre_signal::OutputMode;
use lyre_signal::eq::{Band, BandKind, EqCurve};

/// Frames the ramps around four interruptions close together take at 96 kHz.
const RAMPS: usize = 8 * 481;

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % limit
    }
}

/// Track number in the left channel's upper bits, frame number in the rest.
fn tagged(id: u64, frames: usize) -> Vec<i32> {
    (0..frames as i32)
        .flat_map(|n| [(id as i32) << 9 | n >> 12, (n & 0xFFF) << 3 | 5])
        .collect()
}

/// Which track and frame a pair of 16-bit samples names.
fn read(frame: &[f32]) -> Option<(u64, usize)> {
    let [left, right] = [frame[0], frame[1]].map(|s| s * 32_768.0);
    let is_tag = left.fract() == 0.0 && right.fract() == 0.0 && left > 0.0 && right > 0.0;
    let (left, right) = (left as usize, right as usize);
    (is_tag && right & 7 == 5).then_some(((left >> 9) as u64, (left & 0x1FF) << 12 | right >> 3))
}

/// Stretches of one track without a missing frame, in the order heard, with
/// the frame of the recording they start at.
fn runs(samples: &[f32]) -> Vec<(u64, Range<usize>, usize)> {
    let mut found: Vec<(u64, Range<usize>, usize)> = Vec::new();
    for (at, frame) in samples.chunks_exact(2).enumerate() {
        let Some((id, n)) = read(frame) else {
            continue;
        };
        match found.last_mut() {
            Some((last, range, from)) if (*last, range.end, *from + range.len()) == (id, n, at) => {
                range.end += 1;
            }
            _ => found.push((id, n..n + 1, at)),
        }
    }
    // What a ramp leaves behind can look like a tag, but not for long.
    found.retain(|(_, range, _)| range.len() > 6);
    found
}

struct Loaded {
    frames: usize,
    /// Interrupted by a seek, so its stretches may lie anywhere.
    seeked: bool,
}

struct Session {
    random: Random,
    loaded: BTreeMap<u64, Loaded>,
    /// Also changes tone, gain, mode and crossfades, with tones for tracks.
    with_processing: bool,
    /// Files stall, and the device doesn't wait until the engine is ready.
    is_rough: bool,
    /// Files that may be waiting for the rest of their bytes.
    taps: Vec<Tap>,
}

impl Session {
    fn load(&mut self) -> TrackLoad {
        let id = self.loaded.len() as u64 + 1;
        assert!(id < 63, "out of track numbers");
        let rate = [44_100, 44_100, 48_000, 96_000][self.random.below(4) as usize];
        let (samples, bits) = if self.with_processing {
            // Whole cycles, so that every natural join is smooth.
            (cycles(10 + self.random.below(120) as usize, rate), 16)
        } else {
            (tagged(id, 3_000 + self.random.below(60_000) as usize), 16)
        };
        let bytes = match self.random.below(2) {
            0 => files::wav(&samples, rate, bits),
            _ => files::flac(&samples, rate, bits),
        };
        let loaded = Loaded {
            frames: samples.len() / 2,
            seeked: false,
        };
        self.loaded.insert(id, loaded);
        let limit = if self.is_rough && self.random.below(3) > 0 {
            self.random.below(bytes.len() as u64)
        } else {
            u64::MAX
        };
        let (tap, source) = Tap::new(bytes, limit);
        self.taps.push(tap);
        let mut track = load(id, source, "");
        if self.with_processing {
            track.gain_db = [0.0, 0.0, -6.0, 3.0][self.random.below(4) as usize];
            track.fade_in = Duration::from_millis([0, 0, 50, 400][self.random.below(4) as usize]);
        }
        track
    }

    fn config(&mut self) -> EngineConfig {
        let preamp_db = [0.0, 0.0, -5.0][self.random.below(3) as usize];
        // Far above the tone, so that whole cycles still end at zero.
        let band = Band {
            kind: BandKind::HighShelf,
            hz: 5_000.0,
            gain_db: -4.0,
            q: 0.7,
        };
        EngineConfig {
            mode: [
                OutputMode::MatchSource,
                OutputMode::MatchSource,
                OutputMode::Fixed(96_000),
            ][self.random.below(3) as usize],
            eq: EqCurve {
                preamp_db,
                bands: vec![band; self.random.below(2) as usize],
            },
            volume: [1.0, 1.0, 0.7, 0.3][self.random.below(4) as usize],
            buffer: Duration::from_millis([500, 2_000][self.random.below(2) as usize]),
            ..EngineConfig::default()
        }
    }

    fn command(&mut self, player: &Player) {
        if self.is_rough {
            let patience = [0, 200, 1_000, 5_000][self.random.below(4) as usize];
            player.sim.set_patience(Duration::from_micros(patience));
        }
        if !self.taps.is_empty() && self.random.below(3) == 0 {
            let any = self.random.below(self.taps.len() as u64) as usize;
            self.taps.swap_remove(any).open();
        }
        // Commands mean little while nothing plays.
        let is_playing = player.engine.snapshot().entry.is_some();
        let commands = if self.with_processing { 16 } else { 12 };
        match if is_playing {
            self.random.below(commands)
        } else {
            0
        } {
            0 => {
                let track = self.load();
                player.engine.play(track);
            }
            1..=4 => {
                let track = self.load();
                player.engine.set_next(Some(track));
            }
            5 => player.engine.set_next(None),
            6 => {
                let to = Duration::from_millis(self.random.below(1_200));
                // Close to a join it may be the later track that is meant, and
                // the seek may end that one at once.
                let before = player.engine.snapshot().entry;
                player.engine.seek(to);
                player.run(1);
                let after = player.engine.snapshot().entry;
                let from = before.map_or(u64::MAX, |entry| entry.0);
                let to = after.map_or(u64::MAX, |entry| entry.0);
                for (_, loaded) in self.loaded.range_mut(from..=to.max(from)) {
                    loaded.seeked = true;
                }
            }
            7 => {
                player.engine.pause();
                player.run(self.random.below(3_000) as usize);
                player.engine.resume();
            }
            8 => {
                let name = ["cable", "dongle"][self.random.below(2) as usize];
                player.sim.set_default(&DeviceId(name.into()));
            }
            12.. => player.engine.configure(self.config()),
            _ => {}
        }
        // Often in quick succession, so that they get into each other's way.
        let longest = [20_000, 20_000, 3_000, 500][self.random.below(4) as usize];
        let frames = self.random.below(longest) as usize;
        player.sim.run(frames, 64 + self.random.below(900) as usize);
    }
}

/// A 100 Hz tone.
fn cycles(count: usize, rate: u32) -> Vec<i32> {
    let step = 2.0 * std::f64::consts::PI * 100.0 / f64::from(rate);
    (0..count * rate as usize / 100)
        .flat_map(|n| [(16_000.0 * (step * n as f64).sin()).round() as i32; 2])
        .collect()
}

fn play_session(seed: u64, with_processing: bool) -> (Player, Session) {
    println!("seed {seed}");
    let sim = SimBackend::new(vec![
        device("cable", HDB_630_USB),
        device("dongle", BTD_700),
    ]);
    sim.set_latency([0, 700][seed as usize % 2]);
    let player = Player::with(sim, EngineConfig::default());
    let mut session = Session {
        random: Random(0x9E37_79B9_7F4A_7C15 ^ seed << 32 | seed),
        loaded: BTreeMap::new(),
        with_processing,
        is_rough: seed & 2 == 0,
        taps: Vec::new(),
    };
    let first = session.load();
    session.taps.iter().for_each(Tap::open);
    player.engine.play(first);
    // Only once it has been opened does the device keep pace with the engine.
    player.run(1);
    // Filters are slow without optimisation.
    let commands = if with_processing { 20 } else { 40 };
    for _ in 0..commands {
        session.command(&player);
    }
    player.sim.set_patience(Duration::from_secs(2));
    session.taps.iter().for_each(Tap::open);
    player.run_out();
    // The last track would hide it if playback were stuck.
    player.wait_for_state(PlayState::Stopped);
    let last = session.load();
    let id = last.entry.0;
    session.taps.iter().for_each(Tap::open);
    player.engine.play(last);
    player.run_out();
    player.wait_until_over(id);
    (player, session)
}

fn check(player: &Player, loaded: &BTreeMap<u64, Loaded>) {
    let recordings = player.recordings();
    let heard: Vec<_> = recordings.iter().flat_map(|r| runs(&r.samples)).collect();

    // One track at a time, each ended exactly once.
    let mut story = Vec::new();
    let mut current = None;
    for event in player.events() {
        match event {
            EngineEvent::Started { entry, .. } => {
                assert_eq!(current, None, "{entry:?} started inside another");
                current = Some(entry);
                story.push((entry.0, false));
            }
            EngineEvent::Ended {
                entry, finished, ..
            } => {
                assert_eq!(current.take(), Some(entry), "the wrong one ended");
                story.last_mut().unwrap().1 = finished;
            }
            EngineEvent::TrackFailed { entry, error, .. } => panic!("{entry:?}: {error}"),
            _ => {}
        }
    }
    assert_eq!(current, None);

    // What was heard is what was announced, in that order. A track replaced
    // within its first few frames may be too short to recognise.
    let mut order: Vec<u64> = heard.iter().map(|(id, ..)| *id).collect();
    order.dedup();
    let mut announced = story.iter().map(|(id, _)| *id);
    for id in &order {
        assert!(
            announced.any(|a| a == *id),
            "{id} was heard out of turn: {order:?} {story:?}"
        );
    }

    for (id, finished) in story {
        let own: Vec<_> = heard
            .iter()
            .filter(|(i, ..)| *i == id)
            .map(|(_, r, _)| r.clone())
            .collect();
        let loaded = &loaded[&id];
        let Some(first) = own.first() else {
            assert!(!finished || loaded.seeked, "{id} finished without a sound");
            continue;
        };
        if loaded.seeked {
            continue;
        }
        // A ramp may reach over the join from one track to the next.
        assert!(first.start <= RAMPS, "{id} starts late: {own:?}");
        for pair in own.windows(2) {
            let gap = pair[1].start.checked_sub(pair[0].end);
            assert!(gap.is_some_and(|gap| gap <= RAMPS), "{id} jumps: {own:?}");
        }
        if finished {
            let missing = loaded.frames - own.last().unwrap().end;
            assert!(missing <= RAMPS, "{id} is cut short: {own:?}");
        }
    }
}

/// A few sessions, or as many as `LYRE_SOAK` says. Hundreds take minutes, and
/// only if built with optimisation.
fn seeds(few: u64) -> std::ops::RangeInclusive<u64> {
    let wanted = std::env::var("LYRE_SOAK").ok();
    1..=wanted.and_then(|n| n.parse().ok()).unwrap_or(few)
}

#[test]
fn whatever_the_listener_does_every_frame_is_accounted_for() {
    for seed in seeds(4) {
        let (player, session) = play_session(seed, false);
        check(&player, &session.loaded);
        assert!(session.is_rough || player.engine.snapshot().underruns == 0);
    }
}

#[test]
fn whatever_the_listener_does_nothing_clicks() {
    for seed in seeds(2) {
        let (player, _) = play_session(seed, true);
        for (index, recording) in player.recordings().iter().enumerate() {
            let samples = &recording.samples;
            let steps = samples.iter().zip(samples.iter().skip(2));
            for (at, (a, b)) in steps.enumerate() {
                // The tone's own steps reach 0.007, and 0.02 with 3 dB of gain
                // in the middle of a crossfade.
                let step = (a - b).abs();
                assert!(
                    step < 0.025,
                    "step of {step} at frame {} of {index}",
                    at / 2
                );
            }
        }
    }
}
