//! Turns the timeline into finished samples: equalizer, volume, limiter and
//! dither, or nothing at all where a track should arrive untouched.

use std::sync::Arc;

use lyre_signal::dither::Dither;
use lyre_signal::eq::{Band, EqCurve, Equalizer};
use lyre_signal::gain::Limiter;
use rtrb::Producer;

use crate::render::{Bounds, Strand};
use crate::timeline::{Scratch, Timeline};

/// What the listener set, the same for every track.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Tone {
    pub eq: EqCurve,
    pub volume: f64,
}

impl Tone {
    pub fn is_neutral(&self) -> bool {
        self.eq.is_flat() && self.volume == 1.0
    }
}

/// Leaves room for the rounding after the limiter.
const CEILING_DB: f64 = -0.1;

const CHUNK: u64 = 1024;

/// A chain that takes over in the middle of the music first runs over this many
/// frames of what came before, so that it agrees with one that never stopped.
pub(crate) fn warm_up(eq: &EqCurve, rate: u32) -> u64 {
    // A filter rings for longer the narrower and lower it is. After 4.8 times
    // this the rest is 130 dB down, below the last bit of any device.
    let ringing = |b: &Band| b.q * 10f64.powf(b.gain_db.abs() / 40.0) / b.hz;
    let slowest = eq.bands.iter().map(ringing).fold(0.0, f64::max);
    ((4.8 * slowest).clamp(0.25, 2.0) * f64::from(rate)) as u64
}

struct Master {
    eq: Option<Equalizer>,
    volume: f64,
    limiter: Limiter,
    dither: Dither,
    /// The next frame of the timeline to go in.
    fed: u64,
}

impl Master {
    fn latency(&self) -> u64 {
        self.limiter.latency_frames() as u64
    }

    fn process(&mut self, samples: &mut [f64], out: &mut [f32]) {
        if let Some(eq) = &mut self.eq {
            eq.process(samples);
        }
        if self.volume != 1.0 {
            samples.iter_mut().for_each(|s| *s *= self.volume);
        }
        self.limiter.process(samples);
        self.dither.process(samples, out);
    }
}

/// Writes one strand of finished audio.
pub(crate) struct Writer {
    start: u64,
    /// The next frame to write.
    pub pos: u64,
    /// Silence follows the last track, as far as this strand knows.
    pub closed: bool,
    /// The other end, until it is sent to the callback.
    pub strand: Option<Strand>,
    bounds: Arc<Bounds>,
    audio: Producer<f32>,
    tone: Arc<Tone>,
    rate: u32,
    master: Option<Master>,
    mixed: Vec<f64>,
    finished: Vec<f32>,
    scratch: Scratch,
}

impl Writer {
    pub fn new(strand: Strand, audio: Producer<f32>, tone: Arc<Tone>, rate: u32) -> Self {
        Self {
            start: strand.start,
            pos: strand.start,
            closed: false,
            bounds: Arc::clone(&strand.bounds),
            strand: Some(strand),
            audio,
            tone,
            rate,
            master: None,
            mixed: Vec::new(),
            finished: Vec::new(),
            scratch: Scratch::default(),
        }
    }

    /// Frames the ring holds at most.
    pub fn capacity(&self) -> u64 {
        self.audio.buffer().capacity() as u64 / 2
    }

    /// Every frame of the timeline before this one may have left its mark.
    pub fn used(&self) -> u64 {
        self.master
            .as_ref()
            .map_or(self.pos, |m| m.fed.max(self.pos))
    }

    /// Writes up to `target`, or as far as the samples and the ring allow.
    pub fn produce(&mut self, timeline: &Timeline, target: u64) {
        let ready = timeline.ready(self.closed);
        let end = timeline.end().unwrap_or(u64::MAX);
        loop {
            let room = self.audio.slots() as u64 / 2;
            let goal = target.min(self.pos + room).min(end);
            if self.pos >= goal {
                break;
            }
            let (dither, until) = timeline.dither(self.pos);
            // The plan may already be the one for a tone still to come.
            let dither = dither.or((!self.tone.is_neutral()).then_some(timeline.depth));
            let stop = goal.min(until).min(self.pos + CHUNK);
            let moved = match dither {
                None => self.copy(timeline, stop.min(ready)),
                Some(bits) => self.process(timeline, stop, ready, bits),
            };
            if !moved {
                break;
            }
        }
        let known_end = if self.closed { end } else { u64::MAX };
        self.bounds.set_end(known_end);
    }

    fn copy(&mut self, timeline: &Timeline, stop: u64) -> bool {
        self.master = None;
        if stop <= self.pos {
            return false;
        }
        self.mixed.resize(2 * (stop - self.pos) as usize, 0.0);
        timeline.mix(self.pos, &mut self.mixed, &mut self.scratch);
        self.finished.clear();
        self.finished.extend(self.mixed.iter().map(|s| *s as f32));
        self.push(0);
        true
    }

    fn process(&mut self, timeline: &Timeline, stop: u64, ready: u64, bits: u8) -> bool {
        let master = self.master.get_or_insert_with(|| {
            let start = self.pos.saturating_sub(warm_up(&self.tone.eq, self.rate));
            Master {
                eq: (!self.tone.eq.is_flat()).then(|| Equalizer::new(&self.tone.eq, self.rate)),
                volume: self.tone.volume,
                limiter: Limiter::new(self.rate, CEILING_DB),
                dither: Dither::new(bits, self.start),
                fed: start.max(timeline.oldest()).min(self.pos),
            }
        });
        // The limiter answers late, so it has to be fed further than `stop`.
        let latency = master.latency();
        let from = master.fed;
        let to = (stop + latency).min(from + CHUNK).min(ready);
        if to <= from {
            return false;
        }
        self.mixed.resize(2 * (to - from) as usize, 0.0);
        self.finished.resize(self.mixed.len(), 0.0);
        timeline.mix(from, &mut self.mixed, &mut self.scratch);
        master.process(&mut self.mixed, &mut self.finished);
        master.fed = to;
        let early = (self.pos + latency).saturating_sub(from).min(to - from);
        self.push(early as usize);
        true
    }

    /// Sends the finished frames from number `skip` on.
    fn push(&mut self, skip: usize) {
        let samples = &self.finished[2 * skip..];
        if self.audio.push_entire_slice(samples).is_ok() {
            self.pos += samples.len() as u64 / 2;
        }
    }
}
