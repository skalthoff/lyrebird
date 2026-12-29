//! Which source frame plays at which frame of the output.
//!
//! The timeline counts the frames given to the device. A track gets its place
//! on it once the end of the track before is known. Everything `mix` returns
//! depends only on the places and the decoded samples, so any stretch that is
//! still in memory can be worked out again.

use std::collections::VecDeque;
use std::f64::consts::FRAC_PI_2;
use std::sync::Arc;
use std::time::Duration;

use lyre_signal::OutputPlan;

use crate::decode::DecodeError;
use crate::engine::EntryId;
use crate::feed::{Feeder, FileInfo};
use crate::resample::Kernel;

pub(crate) struct Track {
    pub entry: EntryId,
    pub feeder: Feeder,
    pub gain: f64,
    pub fade_in: Duration,
    /// Where playback begins, for as long as `info` isn't known.
    pub start: Duration,
    pub info: Option<FileInfo>,
    /// Where playback begins or goes on, in the file's frames.
    pub cue: u64,
    samples: VecDeque<f64>,
    /// The file's frame that `samples` starts with.
    base: u64,
    /// No more samples will come.
    pub done: bool,
    pub error: Option<DecodeError>,
    /// Its decoder is gone, so a seek would never be answered.
    pub is_over: bool,
    pub plan: Option<OutputPlan>,
    pub place: Option<Place>,
    /// Its first frame reached the device and `Started` was sent.
    pub started: bool,
    pub asked_for_next: bool,
}

/// Tracks of one rate that follow each other without a gap share a lane: the
/// converter sees them as one signal.
#[derive(Clone)]
pub(crate) struct Lane {
    id: u64,
    kernel: Option<Arc<Kernel>>,
    /// Timeline frame `at` falls on the lane's frame `frame`.
    at: u64,
    frame: i64,
}

pub(crate) struct Place {
    pub lane: Lane,
    /// The lane's frame number for the file's frame 0.
    offset: i64,
    pub begin: u64,
    /// The file's frame at `begin`.
    first: u64,
    /// Frames from `begin` on that overlap the track before.
    fade: u64,
    /// None leaves the samples alone.
    pub dither: Option<u8>,
}

impl Lane {
    fn locate(&self, n: u64) -> (i64, u64) {
        let since = n.saturating_sub(self.at);
        let (frames, past) = match &self.kernel {
            Some(kernel) => kernel.locate(since),
            None => (since, 0),
        };
        (self.frame + frames as i64, past)
    }

    fn first_at(&self, frame: i64) -> u64 {
        let since = (frame - self.frame).max(0) as u64;
        self.at + self.kernel.as_ref().map_or(since, |k| k.first_at(since))
    }

    fn wing(&self) -> i64 {
        self.kernel.as_ref().map_or(0, |k| k.wing() as i64)
    }
}

impl Track {
    pub fn new(
        entry: EntryId,
        feeder: Feeder,
        gain_db: f32,
        start: Duration,
        fade_in: Duration,
    ) -> Self {
        let gain_db = if gain_db.is_finite() { gain_db } else { 0.0 };
        Self {
            entry,
            feeder,
            gain: 10f64.powf(f64::from(gain_db) / 20.0),
            fade_in,
            start,
            info: None,
            cue: 0,
            samples: VecDeque::new(),
            base: 0,
            done: false,
            error: None,
            is_over: false,
            plan: None,
            place: None,
            started: false,
            asked_for_next: false,
        }
    }

    pub fn rate(&self) -> u32 {
        self.info.map_or(1, |info| info.format.sample_rate)
    }

    /// Forgets the samples; the next ones start at `frame`.
    pub fn restart_at(&mut self, frame: u64) {
        self.samples.clear();
        self.base = frame;
        self.cue = frame;
        self.done = false;
        self.error = None;
        self.place = None;
    }

    pub fn push(&mut self, samples: Vec<f64>) {
        self.samples.extend(samples);
    }

    /// The file's frame after the last one decoded.
    pub fn decoded(&self) -> u64 {
        self.base + self.samples.len() as u64 / 2
    }

    /// Its length in frames: what the file said, until the end is known.
    pub fn length(&self) -> Option<u64> {
        if self.done {
            return Some(self.decoded());
        }
        self.info?.estimate
    }

    pub fn is_decoding(&self) -> bool {
        !self.done && (self.info.is_none() || self.decoded() < self.feeder.allowed())
    }

    /// Nothing decoded from `cue` on.
    pub fn is_empty(&self) -> bool {
        self.decoded() <= self.cue
    }

    /// The file's frame that plays at frame `n` of the timeline.
    pub fn frame_at(&self, n: u64) -> u64 {
        let Some(place) = &self.place else {
            return self.cue;
        };
        let frame = (place.lane.locate(n).0 - place.offset).max(0) as u64;
        let last = if self.done { self.decoded() } else { u64::MAX };
        frame.max(place.first).min(last.max(place.first))
    }

    /// The timeline's frame after the last one of this track.
    pub fn end(&self) -> Option<u64> {
        let place = self.place.as_ref().filter(|_| self.done)?;
        Some(place.lane.first_at(self.lane_end(place)).max(place.begin))
    }

    fn lane_end(&self, place: &Place) -> i64 {
        place.offset + self.decoded() as i64
    }

    /// Output before this frame needs no source past what is decoded.
    pub fn settled_until(&self) -> u64 {
        self.place.as_ref().map_or(0, |place| {
            place
                .lane
                .first_at(self.lane_end(place) - place.lane.wing())
                .max(place.begin)
        })
    }

    /// Frames are given up to `keep` of the file.
    fn forget_before(&mut self, keep: i64) {
        let old = (keep.max(0) as u64).saturating_sub(self.base);
        let old = old.min(self.samples.len() as u64 / 2);
        self.samples.drain(..2 * old as usize);
        self.base += old;
    }
}

#[derive(Default)]
pub(crate) struct Timeline {
    /// Played ones still needed, the current one and what follows it.
    pub tracks: Vec<Track>,
    pub current: usize,
    /// The first frame since playback last started cleanly.
    pub begin: u64,
    /// `mix` is right from here on.
    oldest: u64,
    /// The device's depth, for overlaps between untouched tracks.
    pub depth: u8,
    lanes: u64,
}

/// Buffers that `mix` uses again and again.
#[derive(Default)]
pub(crate) struct Scratch {
    lane: Vec<f64>,
    part: Vec<f64>,
}

impl Timeline {
    pub fn current(&self) -> Option<&Track> {
        self.tracks.get(self.current)
    }

    pub fn current_mut(&mut self) -> Option<&mut Track> {
        self.tracks.get_mut(self.current)
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
        self.current = 0;
    }

    /// Takes every track off the timeline and forgets the played ones.
    pub fn lift_all(&mut self) {
        self.tracks.drain(..self.current);
        self.current = 0;
        for track in &mut self.tracks {
            track.place = None;
        }
    }

    /// Puts the current track at `begin`, from its cue on.
    pub fn start(&mut self, begin: u64, plan: OutputPlan, kernel: Option<Arc<Kernel>>) {
        self.begin = begin;
        self.oldest = begin;
        self.depth = plan.device.bits.min(24);
        let id = self.new_lane();
        if let Some(track) = self.tracks.get_mut(self.current) {
            track.plan = Some(plan);
            track.place = Some(Place {
                lane: Lane {
                    id,
                    kernel,
                    at: begin,
                    frame: track.cue as i64,
                },
                offset: 0,
                begin,
                first: track.cue,
                fade: 0,
                dither: plan.dither_bits,
            });
        }
    }

    /// Puts track `index` after the one before it, `fade` frames early.
    pub fn follow(
        &mut self,
        index: usize,
        fade: u64,
        plan: OutputPlan,
        kernel: Option<Arc<Kernel>>,
    ) {
        let same_lane = self.joins(index, fade);
        let id = self.new_lane();
        let (before, after) = self.tracks.split_at_mut(index);
        let (Some(before), Some(track)) = (before.last(), after.first_mut()) else {
            return;
        };
        let (Some(place), Some(end)) = (&before.place, before.end()) else {
            return;
        };
        let begin = end - fade.min(end);
        let (lane, offset) = if same_lane {
            let offset = before.lane_end(place) - track.cue as i64;
            (place.lane.clone(), offset)
        } else {
            let lane = Lane {
                id,
                kernel,
                at: begin,
                frame: track.cue as i64,
            };
            (lane, 0)
        };
        track.plan = Some(plan);
        track.place = Some(Place {
            lane,
            offset,
            begin,
            first: track.cue,
            fade,
            dither: plan.dither_bits,
        });
    }

    /// Whether track `index` can go on in the lane of the one before it.
    fn joins(&self, index: usize, fade: u64) -> bool {
        let rate = |i: usize| self.tracks.get(i).map(Track::rate);
        fade == 0 && index > 0 && rate(index - 1) == rate(index)
    }

    /// The first output frame that changes when track `index` is added right
    /// after the one before it, or taken away again.
    pub fn affected_from(&self, index: usize, fade: u64) -> u64 {
        let Some(before) = index.checked_sub(1).and_then(|i| self.tracks.get(i)) else {
            return 0;
        };
        if self.joins(index, fade) {
            before.settled_until()
        } else {
            before.end().map_or(0, |end| end.saturating_sub(fade))
        }
    }

    pub fn fade_of(&self, index: usize) -> u64 {
        let place = self.tracks.get(index).and_then(|t| t.place.as_ref());
        place.map_or(0, |p| p.fade)
    }

    fn new_lane(&mut self) -> u64 {
        self.lanes += 1;
        self.lanes
    }

    fn placed(&self) -> impl DoubleEndedIterator<Item = (usize, &Track, &Place)> {
        let tracks = self.tracks.iter().enumerate();
        tracks.filter_map(|(i, track)| Some((i, track, track.place.as_ref()?)))
    }

    /// The end of the last placed track, once known.
    pub fn end(&self) -> Option<u64> {
        self.placed().next_back()?.1.end()
    }

    /// `mix` is final before this frame. With `closed`, silence is what
    /// follows the last track.
    pub fn ready(&self, closed: bool) -> u64 {
        let mut limit = 0;
        let mut following: Option<&Place> = None;
        for (_, track, place) in self.placed().rev() {
            let own = match following {
                None if closed && track.done => u64::MAX,
                None => track.settled_until(),
                Some(next) if next.lane.id == place.lane.id => continue,
                Some(_) if track.done => u64::MAX,
                Some(_) => track.settled_until(),
            };
            limit = if following.is_none() {
                own
            } else {
                limit.min(own)
            };
            following = Some(place);
        }
        limit
    }

    /// `mix` can't be repeated before this frame.
    pub fn oldest(&self) -> u64 {
        self.oldest
    }

    /// The depth to round to at frame `n`, and the frame where that may
    /// change.
    pub fn dither(&self, n: u64) -> (Option<u8>, u64) {
        let mut until = u64::MAX;
        for (_, _, place) in self.placed().rev() {
            if place.begin > n {
                until = place.begin;
                continue;
            }
            let faded = place.begin + place.fade;
            if n < faded {
                return (Some(self.depth), until.min(faded));
            }
            return (place.dither, until);
        }
        (None, until)
    }

    /// Writes the timeline from frame `from` on to `out`: converted, with each
    /// track's gain and crossfades, and nothing else done to it.
    pub fn mix(&self, from: u64, out: &mut [f64], scratch: &mut Scratch) {
        out.fill(0.0);
        let to = from + out.len() as u64 / 2;
        for (i, track, place) in self.placed() {
            let next = self.tracks.get(i + 1).and_then(|t| t.place.as_ref());
            let own_end = track.end().unwrap_or(u64::MAX);
            let end = next
                .filter(|next| next.lane.id == place.lane.id)
                .map_or(own_end, |next| next.begin);
            let (first, last) = (place.begin.max(from), end.min(to));
            if first >= last {
                continue;
            }
            self.convert(place, first..last, scratch);
            let fade_out = next.filter(|n| n.fade > 0).map(|n| (n.begin, n.fade));
            let fade_in = (place.fade > 0).then_some((place.begin, place.fade));
            let target = &mut out[2 * (first - from) as usize..];
            for ((n, frame), part) in (first..last)
                .zip(target.chunks_exact_mut(2))
                .zip(scratch.part.chunks_exact(2))
            {
                let mut level = 1.0;
                if let Some((begin, fade)) = fade_in {
                    level *= angle(n, begin, fade).sin();
                }
                if let Some((begin, fade)) = fade_out {
                    level *= angle(n, begin, fade).cos();
                }
                frame[0] += part[0] * level;
                frame[1] += part[1] * level;
            }
        }
    }

    /// Fills `scratch.part` with the lane of `place` at the output's rate.
    fn convert(&self, place: &Place, range: std::ops::Range<u64>, scratch: &mut Scratch) {
        let lane = &place.lane;
        let count = (range.end - range.start) as usize;
        scratch.part.clear();
        let Some(kernel) = &lane.kernel else {
            self.gather(lane, lane.locate(range.start).0, count, &mut scratch.part);
            return;
        };
        let wing = kernel.wing();
        let lowest = lane.locate(range.start).0 - wing as i64 + 1;
        let highest = lane.locate(range.end - 1).0 + wing as i64;
        scratch.lane.clear();
        let needed = (highest - lowest + 1) as usize;
        self.gather(lane, lowest, needed, &mut scratch.lane);
        for n in range {
            let (at, past) = lane.locate(n);
            let window = 2 * (at - wing as i64 + 1 - lowest) as usize;
            let window = &scratch.lane[window..][..4 * wing];
            scratch.part.extend(kernel.frame(window, past));
        }
    }

    /// Appends `count` frames of a lane, with silence where nothing is.
    fn gather(&self, lane: &Lane, from: i64, count: usize, out: &mut Vec<f64>) {
        let start = out.len();
        out.resize(start + 2 * count, 0.0);
        let out = &mut out[start..];
        let to = from + count as i64;
        for (_, track, place) in self.placed().filter(|(.., p)| p.lane.id == lane.id) {
            let base = place.offset + track.base as i64;
            let (first, last) = (base.max(from), track.lane_end(place).min(to));
            if first >= last {
                continue;
            }
            let samples = 2 * (first - base) as usize..2 * (last - base) as usize;
            let target = &mut out[2 * (first - from) as usize..];
            let source = track.samples.range(samples);
            if track.gain == 1.0 {
                target.iter_mut().zip(source).for_each(|(t, s)| *t = *s);
            } else {
                let gained = source.map(|s| s * track.gain);
                target.iter_mut().zip(gained).for_each(|(t, s)| *t = s);
            }
        }
    }

    /// Frees what is only needed for frames before `keep`.
    pub fn trim(&mut self, keep: u64) {
        if keep <= self.oldest {
            return;
        }
        self.oldest = keep;
        for track in &mut self.tracks {
            if let Some(place) = &track.place
                && place.begin < keep
            {
                let frame = place.lane.locate(keep).0 - place.lane.wing() - place.offset;
                track.forget_before(frame);
            }
        }
        while self.current > 0 && self.tracks[0].samples.is_empty() {
            self.tracks.remove(0);
            self.current -= 1;
        }
    }
}

/// How far a crossfade has come at frame `n`, as an angle whose sine and
/// cosine keep the power constant.
fn angle(n: u64, begin: u64, fade: u64) -> f64 {
    let done = (n.saturating_sub(begin) as f64 + 0.5) / fade as f64;
    done.min(1.0) * FRAC_PI_2
}
