//! An engine on a simulated device, with its events kept in a list.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use lyre_engine::sim::{Recording, SimBackend};
use lyre_engine::{
    DeviceId, DeviceInfo, Engine, EngineConfig, EngineEvent, EntryId, MediaSource, PlayState,
    TrackLoad, Transport,
};
use lyre_signal::DeviceFormat;

use super::source;

/// Frames per callback.
pub const BLOCK: usize = 512;

pub struct Player {
    pub sim: Arc<SimBackend>,
    pub engine: Engine,
    events: Arc<(Mutex<Vec<EngineEvent>>, Condvar)>,
}

pub fn device(name: &str, formats: &[DeviceFormat]) -> DeviceInfo {
    DeviceInfo {
        id: DeviceId(name.into()),
        name: name.into(),
        transport: Transport::Usb,
        formats: formats.to_vec(),
    }
}

pub fn load(entry: u64, source: Box<dyn MediaSource>, extension: &str) -> TrackLoad {
    TrackLoad {
        entry: EntryId(entry),
        source,
        extension: Some(extension.into()),
        gain_db: 0.0,
        start: Duration::ZERO,
        fade_in: Duration::ZERO,
    }
}

pub fn track(entry: u64, bytes: Vec<u8>, extension: &str) -> TrackLoad {
    load(entry, source(bytes), extension)
}

impl Player {
    pub fn new(formats: &[DeviceFormat], config: EngineConfig) -> Self {
        Self::with(SimBackend::new(vec![device("headphones", formats)]), config)
    }

    pub fn with(sim: Arc<SimBackend>, config: EngineConfig) -> Self {
        let events = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let heard = Arc::clone(&events);
        let engine = Engine::new(
            sim.clone(),
            config,
            Box::new(move |event| {
                heard.0.lock().unwrap().push(event);
                heard.1.notify_all();
            }),
        );
        Self {
            sim,
            engine,
            events,
        }
    }

    pub fn run(&self, frames: usize) {
        self.sim.run(frames, BLOCK);
    }

    /// Runs until nothing is left to play, but no longer than any test needs.
    pub fn run_out(&self) {
        self.sim.run(5_000_000, BLOCK);
    }

    pub fn recordings(&self) -> Vec<Recording> {
        self.sim.recordings()
    }

    /// The recording, when there should be exactly one.
    pub fn recording(&self) -> Recording {
        let mut all = self.recordings();
        assert_eq!(all.len(), 1, "the device was opened again");
        all.remove(0)
    }

    pub fn events(&self) -> Vec<EngineEvent> {
        self.events.0.lock().unwrap().clone()
    }

    /// Waits until an event like this has arrived, and returns every event so
    /// far.
    #[track_caller]
    pub fn wait_for(&self, wanted: impl Fn(&EngineEvent) -> bool) -> Vec<EngineEvent> {
        let guard = self.events.0.lock().unwrap();
        let limit = Duration::from_secs(5);
        let (events, late) = self
            .events
            .1
            .wait_timeout_while(guard, limit, |events| !events.iter().any(&wanted))
            .unwrap();
        assert!(!late.timed_out(), "never came; got {events:#?}");
        events.clone()
    }

    /// Waits until track `id` is reported as the last one. Events arrive in
    /// order, so everything before it has been reported by then.
    #[track_caller]
    pub fn wait_until_over(&self, id: u64) {
        for _ in 0..2000 {
            if self.story().ends_with(&format!(" E{id} I")) {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("still not over: {}", self.story());
    }

    #[track_caller]
    pub fn wait_for_state(&self, state: PlayState) {
        for _ in 0..2000 {
            if self.engine.snapshot().state == state {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("never got to {state:?}: {:?}", self.engine.snapshot());
    }

    /// The events about tracks, short enough to compare: `S1` started, `E1`
    /// ended, `X1` ended early, `F1` failed, `N1` needs a next one, `I` idle.
    pub fn story(&self) -> String {
        let events = self.events();
        let word = |event: &EngineEvent| match event {
            EngineEvent::Started { entry, .. } => format!("S{}", entry.0),
            EngineEvent::Ended {
                entry, finished, ..
            } => format!("{}{}", if *finished { "E" } else { "X" }, entry.0),
            EngineEvent::NextNeeded { after } => format!("N{}", after.0),
            EngineEvent::TrackFailed { entry, .. } => format!("F{}", entry.0),
            EngineEvent::Idle { .. } => "I".into(),
            EngineEvent::DeviceFailed(_) => "D".into(),
            EngineEvent::StateChanged(_) => String::new(),
        };
        let words: Vec<String> = events.iter().map(word).filter(|w| !w.is_empty()).collect();
        words.join(" ")
    }
}

/// The integers a device of this depth is given. Panics on anything between
/// two steps.
pub fn integers(samples: &[f32], bits: u8) -> Vec<i32> {
    let scale = f64::from(1u32 << (bits - 1));
    let step = |s: &f32| {
        let value = f64::from(*s) * scale;
        assert_eq!(value.fract(), 0.0, "{s} is not on a step");
        value as i32
    };
    samples.iter().map(step).collect()
}

/// Checks that the device got exactly these samples from its first frame on,
/// and silence after them.
#[track_caller]
pub fn assert_exact(recording: &Recording, expected: &[i32], bits: u32) {
    let shift = u32::from(recording.format.bits) - bits;
    let got = integers(&recording.samples, recording.format.bits);
    assert!(got.len() >= expected.len(), "only {} samples", got.len());
    let (audio, rest) = got.split_at(expected.len());
    let wrong = audio
        .iter()
        .zip(expected)
        .position(|(got, expected)| *got != expected << shift);
    assert_eq!(wrong, None, "sample differs");
    assert!(rest.iter().all(|s| *s == 0), "something follows the end");
}
