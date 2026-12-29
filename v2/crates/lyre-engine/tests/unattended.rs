//! The simulated device wakes the engine's worker before every block. Here
//! nothing does but its own timers, as with a real device.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

mod common;

use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use common::clocked::Clocked;
use common::player::track;
use common::{files, full_scale};
use lyre_engine::sim::HDB_630_USB;
use lyre_engine::{Engine, EngineConfig, EngineEvent, PlayState};

#[track_caller]
fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < Duration::from_secs(5), "never {what}");
        std::thread::sleep(Duration::from_micros(200));
    }
}

#[test]
fn the_workers_own_timers_are_enough() {
    let device = Clocked::new(HDB_630_USB);
    let (sender, events) = channel();
    let sender = Mutex::new(sender);
    let engine = Engine::new(
        device.clone(),
        EngineConfig::default(),
        Box::new(move |event| drop(sender.lock().unwrap().send(event))),
    );
    // One join, and one change of format.
    let rates = [44_100, 44_100, 48_000];
    let tracks = [1, 2, 3].map(|seed| full_scale(15_000, 16, seed));
    let load = |n: usize| {
        let bytes = files::wav(&tracks[n], rates[n], 16);
        track(n as u64, bytes, "wav")
    };
    engine.play(load(0));
    for event in &events {
        match event {
            EngineEvent::NextNeeded { after } if after.0 < 2 => {
                engine.set_next(Some(load(after.0 as usize + 1)));
            }
            EngineEvent::Idle { .. } => break,
            _ => {}
        }
    }
    let heard = device.heard();
    let heard = heard.chunks_exact(2).filter(|f| **f != [0.0; 2]).flatten();
    let expected = tracks.iter().flatten().map(|s| *s as f32 / 32_768.0);
    assert!(heard.copied().eq(expected));
    wait_until("closed", || !device.is_open());

    engine.play(load(0));
    for _ in 0..20 {
        wait_until("started", || device.is_running());
        engine.pause();
        wait_until("stopped", || !device.is_running());
        engine.resume();
    }
    wait_until("over", || engine.snapshot().state == PlayState::Stopped);
    wait_until("closed", || !device.is_open());
}
