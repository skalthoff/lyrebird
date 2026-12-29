//! Signals, files and sources shared by the tests.
#![allow(dead_code)]

pub mod clocked;
pub mod files;
pub mod player;

use std::f64::consts::PI;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use lyre_engine::MediaSource;

/// The noise in `fixtures/make.py`: smoothed, from integers only.
pub fn noise(frames: usize, spread: i32) -> Vec<i32> {
    let mut state = 0x2545_F491_u32;
    let mut level = [0i32; 2];
    let mut out = Vec::with_capacity(2 * frames);
    for _ in 0..frames {
        for level in &mut level {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let step = (state % (2 * spread as u32 + 1)) as i32 - spread;
            *level += (step - *level).div_euclid(2);
            out.push(*level);
        }
    }
    out
}

/// Loud noise that uses every bit and never repeats within a test.
pub fn full_scale(frames: usize, bits: u32, seed: u32) -> Vec<i32> {
    let mut state = 0x9E37_79B9 ^ seed.wrapping_mul(0x0100_0193) | 1;
    (0..2 * frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state as i32) >> (32 - bits)
        })
        .collect()
}

/// The tones in `fixtures/make.py`, scaled to ±1.
pub fn tones(frames: usize, rate: u32) -> Vec<f64> {
    (0..frames)
        .flat_map(|n| {
            [220.0, 997.0].map(|hz| {
                (16_000.0 * (2.0 * PI * hz * n as f64 / f64::from(rate)).sin()) / 32_768.0
            })
        })
        .collect()
}

pub fn fixture(name: &str) -> Vec<u8> {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
    std::fs::read(format!("{folder}{name}")).unwrap()
}

pub fn source(bytes: Vec<u8>) -> Box<dyn MediaSource> {
    Box::new(Cursor::new(bytes))
}

/// A file whose bytes arrive when the test says so.
#[derive(Clone)]
pub struct Tap {
    state: Arc<(Mutex<Level>, Condvar)>,
}

struct Level {
    limit: u64,
    broken: bool,
    waiting: bool,
}

impl Tap {
    /// The source and the tap; reads past `limit` bytes wait.
    pub fn new(bytes: Vec<u8>, limit: u64) -> (Self, Box<dyn MediaSource>) {
        let state = Arc::new((
            Mutex::new(Level {
                limit,
                broken: false,
                waiting: false,
            }),
            Condvar::new(),
        ));
        let tap = Self { state };
        let source = Tapped {
            bytes: Cursor::new(bytes),
            tap: tap.clone(),
        };
        (tap, Box::new(source))
    }

    pub fn open(&self) {
        self.change(|level| level.limit = u64::MAX);
    }

    /// Makes waiting and later reads past the limit fail.
    pub fn fail(&self) {
        self.change(|level| level.broken = true);
    }

    pub fn is_waiting(&self) -> bool {
        self.state.0.lock().unwrap().waiting
    }

    fn change(&self, change: impl Fn(&mut Level)) {
        change(&mut self.state.0.lock().unwrap());
        self.state.1.notify_all();
    }
}

struct Tapped {
    bytes: Cursor<Vec<u8>>,
    tap: Tap,
}

impl Read for Tapped {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let end = self.bytes.get_ref().len() as u64;
        let wanted = self.bytes.position() + buffer.len() as u64;
        let (lock, changed) = &*self.tap.state;
        let mut level = lock.lock().unwrap();
        while wanted.min(end) > level.limit {
            if level.broken {
                return Err(io::Error::other("the connection dropped"));
            }
            level.waiting = true;
            level = changed
                .wait_timeout(level, Duration::from_millis(100))
                .unwrap()
                .0;
        }
        level.waiting = false;
        drop(level);
        self.bytes.read(buffer)
    }
}

impl Seek for Tapped {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(to)
    }
}

impl MediaSource for Tapped {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.bytes.get_ref().len() as u64)
    }
}
