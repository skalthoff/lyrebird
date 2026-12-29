//! The real-time side. Everything in `render` runs in the device's callback.
//!
//! Rules: no allocation or free, no locks, no logging, no system calls, no
//! unbounded loops, no panics.
//!
//! The worker hands over finished audio in strands. A strand starts at a frame
//! of the timeline, so a newer one can take over from an older one on an exact
//! frame, and a used one travels back to the worker to be freed there.
#![deny(clippy::disallowed_types, clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use crossbeam_channel::Sender;
use rtrb::{Consumer, Producer};

use crate::worker::Msg;

/// Whether sound is wanted, and since which clean start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Wish {
    /// Grows whenever everything handed over so far became stale.
    pub epoch: u32,
    /// Grows whenever the gate closes, so that the silence after one pause
    /// can't pass for that of the next.
    pub turn: u32,
    pub open: bool,
}

impl Wish {
    fn pack(self) -> u64 {
        u64::from(self.epoch) << 32 | u64::from(self.turn & 0x7FFF_FFFF) << 1 | u64::from(self.open)
    }

    fn unpack(packed: u64) -> Self {
        Self {
            epoch: (packed >> 32) as u32,
            turn: packed as u32 >> 1,
            open: packed & 1 == 1,
        }
    }
}

/// What the worker, the callback and the user interface tell each other.
#[derive(Default)]
pub(crate) struct Meter {
    wish: AtomicU64,
    /// The wish under which the output last went silent.
    quiet: AtomicU64,
    at: AtomicU64,
    heard: AtomicU64,
    starved: AtomicBool,
    underruns: AtomicU64,
    latency: AtomicU32,
}

impl Meter {
    pub fn set_wish(&self, wish: Wish) {
        self.wish.store(wish.pack(), Release);
    }

    /// True once `wish`, which asks for silence, has been met.
    pub fn is_quiet(&self, wish: Wish) -> bool {
        self.quiet.load(Acquire) == wish.pack()
    }

    /// The next frame of the timeline the device will take.
    pub fn at(&self) -> u64 {
        self.at.load(Acquire)
    }

    /// The frame leaving the device now: `at` less what is still on its way.
    pub fn heard(&self) -> u64 {
        self.heard.load(Acquire)
    }

    /// True while the output waits for audio in the middle of a track.
    pub fn is_starved(&self) -> bool {
        self.starved.load(Acquire)
    }

    pub fn underruns(&self) -> u64 {
        self.underruns.load(Relaxed)
    }

    pub fn set_latency(&self, frames: u32) {
        self.latency.store(frames, Relaxed);
    }
}

/// How far a strand may be played. Shared by the callback, which claims frames
/// before it takes them, and the worker, which can put up a fence.
pub(crate) struct Bounds {
    /// High half: frames left before the fence, or `OPEN`. Low half: the next
    /// frame to claim, cut to 32 bits. One word, so that a claim and a fence
    /// can't miss each other.
    gate: AtomicU64,
    /// The frame after the last one there will be, once that is known.
    end: AtomicU64,
    pub start: u64,
}

const OPEN: u32 = u32::MAX;

fn gate(room: u32, next: u64) -> u64 {
    u64::from(room) << 32 | u64::from(next as u32)
}

fn parts(gate: u64) -> (u32, u32) {
    ((gate >> 32) as u32, gate as u32)
}

impl Bounds {
    pub fn new(start: u64) -> Self {
        Self {
            gate: AtomicU64::new(gate(OPEN, start)),
            end: AtomicU64::new(u64::MAX),
            start,
        }
    }

    pub fn set_end(&self, end: u64) {
        self.end.store(end, Release);
    }

    /// Stops playback of this strand at `frame`. False if the callback has
    /// taken that frame already. `near` is any recent value of `Meter::at`.
    pub fn fence(&self, frame: u64, near: u64) -> bool {
        let mut seen = self.gate.load(Acquire);
        loop {
            let (_, low) = parts(seen);
            let next = near.wrapping_add_signed(i64::from(low.wrapping_sub(near as u32) as i32));
            // A strand that hasn't begun can always be held back.
            if next > frame && next != self.start {
                return false;
            }
            let room = u32::try_from(frame.saturating_sub(next)).unwrap_or(OPEN);
            let fenced = u64::from(room) << 32 | u64::from(low);
            match self.gate.compare_exchange(seen, fenced, AcqRel, Acquire) {
                Ok(_) => return true,
                Err(now) => seen = now,
            }
        }
    }

    fn room(&self) -> u64 {
        match parts(self.gate.load(Acquire)).0 {
            OPEN => u64::MAX,
            room => u64::from(room),
        }
    }

    /// Takes up to `frames` more; fewer when the fence is nearer.
    fn claim(&self, frames: usize) -> usize {
        let mut seen = self.gate.load(Acquire);
        // It only changes under us when the worker moves the fence, which it
        // does far less often than once per callback.
        for _ in 0..8 {
            let (room, low) = parts(seen);
            let taken = (frames as u64).min(u64::from(room)) as u32;
            let left = if room == OPEN { OPEN } else { room - taken };
            let next = u64::from(left) << 32 | u64::from(low.wrapping_add(taken));
            match self.gate.compare_exchange(seen, next, AcqRel, Acquire) {
                Ok(_) => return taken as usize,
                Err(now) => seen = now,
            }
        }
        0
    }
}

/// Finished audio from `start` on.
pub(crate) struct Strand {
    pub serial: u64,
    pub epoch: u32,
    pub start: u64,
    /// Frames over which it replaces the strand before it.
    pub fade: u32,
    /// Starts at full level instead of ramping up.
    pub abrupt: bool,
    pub audio: Consumer<f32>,
    pub bounds: Arc<Bounds>,
}

impl Strand {
    fn stored(&self) -> u64 {
        self.audio.slots() as u64 / 2
    }

    /// Frames that can be taken now.
    fn ready(&self) -> u64 {
        self.stored().min(self.bounds.room())
    }

    /// Fills the front of `out` and returns the frames written.
    fn take(&mut self, out: &mut [f32]) -> usize {
        let frames = (out.len() / 2).min(self.stored() as usize);
        let frames = self.bounds.claim(frames);
        let Ok(chunk) = self.audio.read_chunk(2 * frames) else {
            return 0;
        };
        let (first, second) = chunk.as_slices();
        for (to, from) in out.iter_mut().zip(first.iter().chain(second)) {
            *to = *from;
        }
        chunk.commit_all();
        frames
    }

    /// The next frame, which stays where it is.
    fn first(&mut self) -> [f32; 2] {
        let chunk = self.audio.read_chunk(2);
        chunk.map_or([0.0; 2], |chunk| {
            *chunk.as_slices().0.first_chunk().unwrap_or(&[0.0; 2])
        })
    }

    fn skip(&mut self, frames: u64) {
        let frames = self.bounds.claim(frames.min(self.stored()) as usize);
        if let Ok(chunk) = self.audio.read_chunk(2 * frames) {
            chunk.commit_all();
        }
    }
}

/// Moves finished frames from the ring to the device.
pub struct Renderer {
    meter: Arc<Meter>,
    control: Consumer<Strand>,
    retired: Producer<Strand>,
    /// Only the simulated device talks to the worker directly.
    worker: Sender<Msg>,

    current: Option<Strand>,
    /// Gives way to `current`, with the frames that takes and has left.
    fading: Option<(Strand, u32, u32)>,
    /// Take over one after the other, in the order they start. Never grows
    /// past the `WAITING` places it is made with.
    coming: VecDeque<Strand>,

    at: u64,
    /// Audio frames among those still inside the device.
    lag: u64,
    level: f32,
    step: f32,
    last: [f32; 2],
    /// Added to the output and fading away, where the sound would jump.
    tail: [f32; 2],
    tail_level: f32,
    /// Holds back until this much is ready, at a start and after a shortage.
    enough: u64,
    waiting: bool,
    /// Running out of audio before the end of a track.
    starving: bool,
}

/// Room for every strand on its way in or out.
pub(crate) const STRANDS: usize = 16;

/// More than changes of tone, track and next track can ever pile up.
const WAITING: usize = 8;

/// Ramps hide the jump when sound starts or stops in the middle of a track.
const RAMP_SECONDS: f32 = 0.005;

impl Renderer {
    pub(crate) fn new(
        meter: Arc<Meter>,
        control: Consumer<Strand>,
        retired: Producer<Strand>,
        worker: Sender<Msg>,
        sample_rate: u32,
        enough: u64,
    ) -> Self {
        let at = meter.at();
        Self {
            meter,
            control,
            retired,
            worker,
            current: None,
            fading: None,
            coming: VecDeque::with_capacity(WAITING),
            at,
            lag: 0,
            level: 0.0,
            step: 1.0 / (RAMP_SECONDS * sample_rate as f32).max(1.0),
            last: [0.0; 2],
            tail: [0.0; 2],
            tail_level: 0.0,
            enough,
            waiting: true,
            starving: false,
        }
    }

    pub(crate) fn worker(&self) -> Sender<Msg> {
        self.worker.clone()
    }

    /// Fills `out` (interleaved stereo). Writes silence for what isn't there
    /// and counts it as an underrun only while audio was expected.
    pub fn render(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        let frames = out.len() / 2;
        let wish = Wish::unpack(self.meter.wish.load(Acquire));
        let mut done = 0;
        // Each pass ends at a change of strand or level or at the block's end.
        for _ in 0..16 {
            let Some(rest) = out.get_mut(2 * done..2 * frames).filter(|r| !r.is_empty()) else {
                break;
            };
            match self.pass(rest, wish) {
                0 => break,
                n => done += n,
            }
        }
        self.add_tail(out.get_mut(2 * done..).unwrap_or(&mut []));
        self.report(wish, done as u64, (frames - done) as u64);
    }

    fn add_tail(&mut self, out: &mut [f32]) {
        if self.tail_level > 0.0 {
            for frame in out.chunks_exact_mut(2) {
                self.tail_level = (self.tail_level - self.step).max(0.0);
                for (sample, tail) in frame.iter_mut().zip(self.tail) {
                    *sample += tail * self.tail_level;
                }
            }
        }
        if let Some(last) = out.last_chunk() {
            self.last = *last;
        }
    }

    /// True when a block of `frames` would come out whole, or when silence is
    /// what should come out. For the simulated device, which can wait.
    pub(crate) fn can_fill(&mut self, frames: usize) -> bool {
        let wish = Wish::unpack(self.meter.wish.load(Acquire));
        self.adopt(wish);
        if self.is_closing(wish) {
            return !self.meter.is_quiet(wish) || self.lag > 0;
        }
        let (supply, ended) = self.supply();
        if ended {
            return supply > 0 || self.lag > 0;
        }
        let needed = frames as u64 + self.ramp();
        supply
            >= if self.waiting {
                self.enough.max(needed)
            } else {
                needed
            }
    }

    fn ramp(&self) -> u64 {
        (1.0 / self.step) as u64 + 1
    }

    fn is_closing(&self, wish: Wish) -> bool {
        let stale = |strand: &Strand| strand.epoch != wish.epoch;
        !wish.open || self.current.as_ref().is_none_or(stale)
    }

    /// Writes some frames to the front of `out`; 0 means silence from here to
    /// the end of the block.
    fn pass(&mut self, out: &mut [f32], wish: Wish) -> usize {
        self.adopt(wish);
        if self
            .fading
            .as_ref()
            .is_some_and(|(old, ..)| old.ready() == 0)
        {
            self.cut_fade_short();
        }
        let closing = self.is_closing(wish);
        if self.is_silent() && closing {
            return 0;
        }
        let (supply, ended) = self.supply();
        let frames = out.len() as u64 / 2;
        let needed = frames + self.ramp();
        if self.waiting {
            if supply == 0 || supply < self.enough.max(needed) && !ended {
                return 0;
            }
            self.waiting = false;
        }
        if supply == 0 {
            return self.run_out(ended);
        }
        let short = !ended && supply < needed;
        if short && !closing && !self.starving {
            self.meter.underruns.fetch_add(1, Relaxed);
        }
        self.starving = short && !closing;
        if self.starving && self.level == 0.0 {
            // After a pause. It is better not to begin than to stop again.
            return self.run_out(false);
        }

        let mut frames = frames.min(supply);
        if let Some(coming) = self.coming.front()
            && coming.start > self.at
        {
            frames = frames.min(coming.start - self.at);
        }
        if let Some((old, _, left)) = &self.fading {
            frames = frames.min(u64::from(*left)).min(old.ready());
        }
        let target = if closing || self.starving { 0.0 } else { 1.0 };
        if self.level != target {
            // One pass per ramp, so that a level of exactly 1 copies samples.
            let steps = ((self.level - target).abs() / self.step).ceil() as u64;
            frames = frames.min(steps.max(1));
        }
        let Some(out) = out.get_mut(..2 * frames as usize) else {
            return 0;
        };
        let taken = self.current.as_mut().map_or(0, |strand| strand.take(out));
        let Some(out) = out.get_mut(..2 * taken) else {
            return 0;
        };
        if taken == 0 {
            return self.run_out(false);
        }
        self.at += taken as u64;
        self.mix_in_fading(out);
        if self.level != target {
            let step = if target > self.level {
                self.step
            } else {
                -self.step
            };
            for frame in out.chunks_exact_mut(2) {
                self.level = (self.level + step).clamp(0.0, 1.0);
                frame.iter_mut().for_each(|s| *s *= self.level);
            }
            if self.level == 0.0 && self.starving {
                self.starving = false;
                self.waiting = true;
            }
        }
        self.add_tail(out);
        taken
    }

    /// Nothing is left, for now or because the tracks are over.
    fn run_out(&mut self, ended: bool) -> usize {
        self.starving = false;
        self.waiting = true;
        if !ended && self.level > 0.0 {
            // The worker fenced off the rest, or a file stalled in mid-ramp.
            self.tail = self.last;
            self.tail_level = 1.0;
        }
        // What follows the end of a track is the start of another.
        self.level = if ended { 1.0 } else { 0.0 };
        0
    }

    fn is_silent(&self) -> bool {
        self.waiting || self.level == 0.0
    }

    fn mix_in_fading(&mut self, out: &mut [f32]) {
        let Some((old, length, left)) = &mut self.fading else {
            return;
        };
        // The blocks this is used for are at most one crossfade long; the
        // array is on the stack.
        let mut buffer = [0.0; 256];
        let mut finished = *left == 0;
        for part in out.chunks_mut(buffer.len()) {
            let Some(old_part) = buffer.get_mut(..part.len()) else {
                break;
            };
            let taken = old.take(old_part);
            finished |= 2 * taken < part.len();
            for (new, old) in part
                .chunks_exact_mut(2)
                .zip(old_part.chunks_exact(2))
                .take(taken)
            {
                let share = *left as f32 / *length as f32;
                for (new, old) in new.iter_mut().zip(old) {
                    *new += (old - *new) * share;
                }
                *left = left.saturating_sub(1);
            }
        }
        if (finished || *left == 0)
            && let Some((old, ..)) = self.fading.take()
        {
            self.retire(old);
        }
    }

    /// Frames ready to play from here, across a change of strand, and whether
    /// the timeline ends with them.
    fn supply(&self) -> (u64, bool) {
        let Some(current) = &self.current else {
            return (0, false);
        };
        let (mut supply, mut end) = (current.ready(), current.bounds.end.load(Acquire));
        for coming in &self.coming {
            if self.at + supply < coming.start {
                break;
            }
            let gap = coming.start.saturating_sub(self.at);
            let late = self.at.saturating_sub(coming.start);
            supply = gap + coming.ready().saturating_sub(late);
            end = coming.bounds.end.load(Acquire);
        }
        (supply, self.at + supply >= end)
    }

    /// Takes over what the worker sent and changes strands when it is time.
    fn adopt(&mut self, wish: Wish) {
        let is_stale = |strand: &Strand| strand.epoch != wish.epoch;
        if self.current.as_ref().is_some_and(is_stale) && self.is_silent() {
            for _ in 0..WAITING {
                if let Some(strand) = self.coming.pop_front() {
                    self.retire(strand);
                }
            }
            let fading = self.fading.take().map(|(strand, ..)| strand);
            for strand in [self.current.take(), fading].into_iter().flatten() {
                self.retire(strand);
            }
        }
        for _ in 0..STRANDS {
            // Every strand held needs a place in the way back.
            let held = self.coming.len() + 3;
            if self.retired.slots() < held || self.coming.len() == WAITING {
                break;
            }
            // One for a new start waits until the last sound has faded.
            let is_start = self.current.as_ref().is_none_or(is_stale);
            let Ok(next) = self.control.peek() else {
                break;
            };
            if !is_stale(next) && is_start && self.current.is_some() {
                break;
            }
            // Sent after `wish` was read. The next block will know about it.
            if next.epoch.wrapping_sub(wish.epoch).cast_signed() > 0 {
                break;
            }
            let Ok(next) = self.control.pop() else {
                break;
            };
            if is_stale(&next) {
                self.retire(next);
            } else if is_start {
                self.at = next.start;
                self.lag = 0;
                self.level = if next.abrupt { 1.0 } else { 0.0 };
                self.waiting = true;
                self.starving = false;
                self.current = Some(next);
            } else {
                // It replaces everything sent before it from there on.
                for _ in 0..WAITING {
                    if self
                        .coming
                        .back()
                        .is_some_and(|old| old.start >= next.start)
                        && let Some(old) = self.coming.pop_back()
                    {
                        self.retire(old);
                    }
                }
                self.coming.push_back(next);
            }
        }
        // Two in a row when the first one is fenced off right away.
        for _ in 0..WAITING {
            if !self.change_strand() {
                break;
            }
        }
    }

    fn change_strand(&mut self) -> bool {
        // One whose successor is due as well has nothing to add.
        if self.coming.get(1).is_some_and(|next| next.start <= self.at)
            && let Some(skipped) = self.coming.pop_front()
        {
            self.retire(skipped);
            return true;
        }
        let Some(coming) = self.coming.front() else {
            return false;
        };
        let Some(late) = self.at.checked_sub(coming.start) else {
            return false;
        };
        let ended = coming.start + coming.ready() >= coming.bounds.end.load(Acquire);
        let is_whole = ended || coming.stored() >= coming.bounds.room();
        // With nothing left in the old one there is nothing to fade out of.
        let is_dry = self.current.as_ref().is_none_or(|old| old.ready() == 0);
        let is_change = coming.fade > 0;
        let fade = if is_dry { 0 } else { coming.fade };
        let ready = is_whole || coming.ready() > late + u64::from(fade);
        // A crossfade may finish first, but a track starts on its frame.
        if !ready || self.fading.is_some() && fade > 0 {
            return false;
        }
        let Some(mut coming) = self.coming.pop_front() else {
            return false;
        };
        coming.skip(late);
        let old = self.current.replace(coming);
        self.cut_fade_short();
        if let Some(old) = old {
            if fade > 0 && !self.waiting {
                self.fading = Some((old, fade, fade));
            } else {
                self.retire(old);
            }
        }
        if is_change && fade == 0 {
            self.hide_jump();
        }
        true
    }

    /// Goes over to `current` at once.
    fn cut_fade_short(&mut self) {
        let Some((old, ..)) = self.fading.take() else {
            return;
        };
        self.retire(old);
        self.hide_jump();
    }

    /// Lets the difference between the last frame and the next one fade away.
    fn hide_jump(&mut self) {
        if !self.waiting
            && let Some(current) = &mut self.current
        {
            let first = current.first();
            self.tail = [0, 1].map(|side| self.last[side] - first[side] * self.level);
            self.tail_level = 1.0;
        }
    }

    fn retire(&mut self, strand: Strand) {
        if let Err(rtrb::PushError::Full(strand)) = self.retired.push(strand) {
            // Never reached, as `adopt` keeps room. Losing the memory would
            // still be better than freeing it here.
            std::mem::forget(strand);
        }
    }

    fn report(&mut self, wish: Wish, sound: u64, silence: u64) {
        let latency = u64::from(self.meter.latency.load(Relaxed));
        self.lag = (self.lag + sound).min(latency).saturating_sub(silence);
        self.meter.at.store(self.at, Release);
        self.meter
            .heard
            .store(self.at - self.lag.min(self.at), Release);
        let closing = self.is_closing(wish);
        if closing && self.is_silent() && self.tail_level == 0.0 {
            self.meter.quiet.store(wish.pack(), Release);
        }
        let (_, ended) = self.supply();
        let starved = self.waiting && !closing && !ended;
        self.meter.starved.store(starved, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtrb::RingBuffer;

    #[test]
    fn the_callback_and_a_fence_agree_on_every_frame() {
        let mut kept = 0;
        for round in 0..2_000u64 {
            let bounds = Arc::new(Bounds::new(1));
            let callback = Arc::clone(&bounds);
            let thread = std::thread::spawn(move || {
                let mut taken = 0;
                for _ in 0..400 {
                    taken += callback.claim(3);
                }
                taken
            });
            for _ in 0..round % 97 * 8 {
                std::hint::spin_loop();
            }
            // Room for frames 1 to 600.
            let held = bounds.fence(601, 1);
            let taken = thread.join().unwrap();
            assert_eq!(taken, if held { 600 } else { 1_200 });
            kept += usize::from(held);
        }
        assert!(kept > 0);
    }

    /// A renderer at 48 kHz, whose ramps take 240 frames.
    struct Rig {
        meter: Arc<Meter>,
        control: Producer<Strand>,
        renderer: Renderer,
        _retired: Consumer<Strand>,
    }

    impl Rig {
        fn new() -> Self {
            let meter = Arc::new(Meter::default());
            let (control, strands) = RingBuffer::new(STRANDS);
            let (used, retired) = RingBuffer::new(2 * STRANDS);
            let (worker, _) = crossbeam_channel::unbounded();
            let renderer = Renderer::new(Arc::clone(&meter), strands, used, worker, 48_000, 1);
            let rig = Self {
                meter,
                control,
                renderer,
                _retired: retired,
            };
            rig.wish(0, true);
            rig
        }

        fn wish(&self, epoch: u32, open: bool) -> Wish {
            let turn = u32::from(!open);
            let wish = Wish { epoch, turn, open };
            self.meter.set_wish(wish);
            wish
        }

        /// `frames` frames of the same value from frame `start` on.
        fn send(&mut self, start: u64, fade: u32, frames: usize, value: f32) -> Arc<Bounds> {
            let (mut sink, audio) = RingBuffer::new(8_000);
            sink.push_entire_slice(&vec![value; 2 * frames]).unwrap();
            let bounds = Arc::new(Bounds::new(start));
            let strand = Strand {
                serial: start,
                epoch: Wish::unpack(self.meter.wish.load(Acquire)).epoch,
                start,
                fade,
                abrupt: true,
                audio,
                bounds: Arc::clone(&bounds),
            };
            assert!(self.control.push(strand).is_ok());
            bounds
        }

        /// The left channel, played 50 frames at a time.
        fn play(&mut self, frames: usize) -> Vec<f32> {
            let mut out = vec![0.0; 2 * frames];
            for block in out.chunks_mut(100) {
                self.renderer.render(block);
            }
            out.into_iter().step_by(2).collect()
        }
    }

    #[test]
    fn nothing_past_a_fence_is_played_even_if_its_replacement_is_late() {
        let mut rig = Rig::new();
        let old = rig.send(1, 0, 2_000, 0.5);
        assert_eq!(rig.play(100), [0.5; 100]);

        assert!(!old.fence(100, rig.meter.at()));
        assert!(old.fence(151, rig.meter.at()));
        // It fades out from the start, as the end is nearer than a ramp.
        let end = rig.play(100);
        assert!(end.windows(2).all(|s| s[1] < s[0] && s[0] - s[1] < 0.0022));
        assert_eq!(rig.meter.at(), 151);

        // Then the new one starts on its frame.
        assert_eq!(rig.play(400)[300..], [0.0; 100]);
        rig.send(151, 0, 2_000, 0.25);
        assert_eq!(rig.play(400)[300..], [0.25; 100]);
        assert_eq!(rig.meter.at(), 151 + 400);
    }

    #[test]
    fn audio_sent_while_a_block_is_under_way_is_kept_for_the_next_one() {
        let mut rig = Rig::new();
        // The callback has read the wish; then the worker starts afresh.
        let before = rig.wish(0, true);
        rig.wish(1, true);
        rig.send(1, 0, 2_000, 0.5);
        assert_eq!(rig.renderer.pass(&mut [0.0; 100], before), 0);
        assert_eq!(rig.play(100), [0.5; 100]);
    }

    #[test]
    fn a_change_of_tone_that_comes_too_late_for_its_crossfade_is_still_made() {
        let mut rig = Rig::new();
        // The first change has too little for its crossfade, and what it has
        // ends with the old audio. The second one goes on from there.
        rig.send(1, 0, 1_000, 0.5);
        rig.send(901, 480, 100, 0.4);
        rig.send(951, 480, 3_000, 0.25);
        let out = rig.play(2_000);
        assert!(out.windows(2).all(|s| (s[1] - s[0]).abs() < 0.0015));
        assert_eq!(out[..900], [0.5; 900]);
        assert_eq!(out[1_500..], [0.25; 500]);
    }

    #[test]
    fn a_pause_with_little_left_goes_on_only_when_there_is_more() {
        let mut rig = Rig::new();
        rig.send(1, 0, 600, 0.5);
        rig.play(100);
        rig.wish(0, false);
        // Less than a ramp is left after this one.
        assert_eq!(rig.play(400)[300..], [0.0; 100]);
        rig.wish(0, true);
        assert_eq!(rig.play(100), [0.0; 100]);
        assert!(rig.meter.is_starved());
        rig.send(341, 0, 2_000, 0.5);
        let out = rig.play(400);
        assert!(out[0] < 0.0022 && out.windows(2).all(|s| s[1] - s[0] < 0.0022));
        assert_eq!(out[300..], [0.5; 100]);
    }
}
