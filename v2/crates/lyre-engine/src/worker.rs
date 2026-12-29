//! The worker thread: decides what plays, keeps the ring filled and tells the
//! listener's side what happened.
//!
//! It sleeps until a message arrives or until the playing audio needs it, and
//! every time it wakes it compares what is wanted with what is, and closes the
//! difference. Nothing it does waits for a file.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use lyre_signal::{DeviceFormat, OutputPlan, PlanRequest, SourceFormat, plan};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::chain::{Tone, Writer, warm_up};
use crate::decode::DecodeError;
use crate::device::{DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputBackend, OutputStream};
use crate::engine::{
    Board, EngineConfig, EngineEvent, EntryId, Mark, PlayState, Published, TrackLoad,
};
use crate::feed::{Fed, Feed, Feeder, frames_in, time_of};
use crate::render::{Bounds, Meter, Renderer, STRANDS, Strand, Wish};
use crate::resample::Kernel;
use crate::timeline::{Timeline, Track};

pub(crate) enum Msg {
    Play(TrackLoad),
    SetNext(Option<TrackLoad>),
    Pause,
    Resume,
    Seek(Duration),
    Stop,
    Configure(EngineConfig),
    Device(DeviceEvent),
    Fed(Fed),
    /// From the simulated device: catch up, then answer.
    Nudge(Sender<Progress>),
    Quit,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Progress {
    pub wants_sound: bool,
    /// Decoders are still working on what was asked of them.
    pub is_decoding: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Stopped,
    Paused,
    Playing,
}

struct Output {
    stream: Box<dyn OutputStream>,
    device: DeviceInfo,
    format: DeviceFormat,
    exclusive: bool,
    control: Producer<Strand>,
    retired: Consumer<Strand>,
    running: bool,
    /// Has to be opened again before it is used for anything new.
    stale: bool,
}

/// A strand the callback may be using.
struct Live {
    serial: u64,
    bounds: Arc<Bounds>,
    tone: Arc<Tone>,
}

/// Decoded audio kept ready past what the ring holds.
const DECODE_AHEAD: Duration = Duration::from_secs(1);
/// Playback starts, or goes on after a shortage, with this much in the ring.
const HEAD_START: Duration = Duration::from_millis(250);
/// A changed tone takes over this far ahead of the device.
const SPLICE_AHEAD: Duration = Duration::from_millis(40);
const SPLICE_FADE: Duration = Duration::from_millis(10);
const NEXT_NEEDED: Duration = Duration::from_secs(20);
/// While a ramp or a change of strand is under way.
const POLL: Duration = Duration::from_millis(3);
const LONGEST_POLL: Duration = Duration::from_millis(100);
/// A device that stopped asking for audio isn't waited for any longer.
const HUNG: Duration = Duration::from_secs(1);

pub(crate) struct Worker {
    backend: Arc<dyn OutputBackend>,
    inbox: Receiver<Msg>,
    /// Handed to the threads that report back.
    this: Sender<Msg>,
    events: Sender<EngineEvent>,
    board: Arc<Board>,
    meter: Arc<Meter>,
    config: EngineConfig,
    tone: Arc<Tone>,

    want: Want,
    shown: PlayState,
    /// The track of the last `Play`.
    since: Option<EntryId>,
    timeline: Timeline,
    out: Option<Output>,
    writer: Option<Writer>,
    /// Strands the callback hasn't been given yet.
    queue: VecDeque<Strand>,
    /// In the order they were made. Later ones win from their start on.
    live: Vec<Live>,
    wish: Wish,
    wished: Instant,
    /// No frame from here on was ever used for anything.
    horizon: u64,
    last_id: u64,
    /// The tone or a plan changed and what's in the ring doesn't show it yet.
    retune: bool,
    /// The last change of tone is under way until this frame.
    retuned_until: u64,
    refused: Vec<(DeviceId, DeviceFormat)>,
    kernels: Vec<Arc<Kernel>>,
    /// The device's progress at the last wake-up, and when it last made any.
    seen_at: u64,
    moved: Instant,
}

impl Worker {
    pub fn new(
        backend: Arc<dyn OutputBackend>,
        config: EngineConfig,
        (this, inbox): (Sender<Msg>, Receiver<Msg>),
        events: Sender<EngineEvent>,
        board: Arc<Board>,
    ) -> Self {
        Self {
            backend,
            inbox,
            this,
            events,
            meter: Arc::clone(&board.meter),
            board,
            tone: Arc::new(tone(&config)),
            config,
            want: Want::Stopped,
            shown: PlayState::Stopped,
            since: None,
            timeline: Timeline::default(),
            out: None,
            writer: None,
            queue: VecDeque::new(),
            live: Vec::new(),
            wish: Wish::default(),
            wished: Instant::now(),
            horizon: 0,
            last_id: 0,
            retune: false,
            retuned_until: 0,
            refused: Vec::new(),
            kernels: Vec::new(),
            seen_at: 0,
            moved: Instant::now(),
        }
    }

    pub fn run(mut self) {
        loop {
            let first = match self.next_wake() {
                None => self.inbox.recv().ok(),
                Some(wait) => match self.inbox.recv_timeout(wait) {
                    Err(RecvTimeoutError::Timeout) => None,
                    message => message.ok(),
                },
            };
            self.board.count_wake_up();
            let mut nudges = Vec::new();
            let mut next = first;
            while let Some(message) = next {
                match message {
                    Msg::Quit => return self.quit(),
                    Msg::Nudge(reply) => nudges.push(reply),
                    message => self.handle(message),
                }
                next = self.inbox.try_recv().ok();
            }
            self.step();
            for reply in nudges {
                let _ = reply.send(Progress {
                    wants_sound: self.want == Want::Playing,
                    is_decoding: self.timeline.tracks.iter().any(Track::is_decoding),
                });
            }
        }
    }

    /// Lets a playing stream ramp down before it is dropped.
    fn quit(mut self) {
        self.close_gate();
        let deadline = Instant::now() + 10 * POLL;
        while !self.is_settled() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
    }

    fn send(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn handle(&mut self, message: Msg) {
        // Commands act on the track the device is at now.
        self.observe();
        match message {
            Msg::Play(load) => {
                self.leave_all();
                self.refused.clear();
                self.since = Some(load.entry);
                let track = self.load(load);
                self.timeline.tracks.push(track);
                self.want = Want::Playing;
            }
            Msg::SetNext(load) => {
                self.drop_following();
                if let Some(load) = load
                    && self.timeline.current().is_some()
                {
                    let track = self.load(load);
                    self.timeline.tracks.push(track);
                }
            }
            Msg::Pause => {
                if self.want == Want::Playing {
                    self.want = Want::Paused;
                }
            }
            Msg::Resume => {
                if self.want == Want::Paused {
                    self.want = Want::Playing;
                }
            }
            Msg::Seek(to) => self.seek(to),
            Msg::Stop => {
                self.leave_all();
                self.want = Want::Stopped;
            }
            Msg::Configure(config) => self.configure(config),
            Msg::Device(event) => self.device_changed(event),
            Msg::Fed(fed) => self.fed(fed),
            Msg::Nudge(_) | Msg::Quit => {}
        }
    }

    fn load(&mut self, load: TrackLoad) -> Track {
        self.last_id += 1;
        let worker = self.this.clone();
        let send = move |fed| {
            let _ = worker.send(Msg::Fed(fed));
        };
        let feeder = Feeder::new(self.last_id, load.source, load.extension, load.start, send);
        Track::new(load.entry, feeder, load.gain_db, load.start, load.fade_in)
    }

    fn seek(&mut self, to: Duration) {
        let Some(track) = self.timeline.current_mut().filter(|t| !t.is_over) else {
            return;
        };
        track.feeder.seek(to);
        track.start = to;
        let total = track.info.and_then(|info| info.total).unwrap_or(u64::MAX);
        track.restart_at(frames_in(to, track.rate()).min(total));
        self.timeline.lift_all();
        self.silence();
    }

    fn fed(
        &mut self,
        Fed {
            feeder,
            serial,
            feed,
        }: Fed,
    ) {
        let mut tracks = self.timeline.tracks.iter_mut();
        let Some(index) = tracks.position(|t| t.feeder.id == feeder) else {
            return;
        };
        let track = &mut self.timeline.tracks[index];
        // Whether the file opens doesn't depend on a seek made meanwhile.
        let about_the_file = track.info.is_none() || matches!(feed, Feed::Over(_));
        if serial != track.feeder.serial && !about_the_file {
            return;
        }
        match feed {
            Feed::Opened(info) => {
                track.info = Some(info);
                let total = info.total.unwrap_or(u64::MAX);
                track.cue = frames_in(track.start, info.format.sample_rate).min(total);
            }
            Feed::Landed(frame) => track.restart_at(frame),
            Feed::Samples(samples) => track.push(samples),
            Feed::End => track.done = true,
            Feed::Failed(error) => {
                track.done = true;
                track.error = Some(error);
            }
            Feed::Over(error) => {
                track.done = true;
                track.error = Some(error);
                track.is_over = true;
            }
        }
        // A start past the end is no reason to give up on the file either.
        let is_useless =
            track.done && track.is_empty() && (track.error.is_some() || track.cue == 0);
        if index > self.timeline.current && is_useless {
            let track = self.timeline.tracks.remove(index);
            self.track_failed(track);
        }
    }

    fn track_failed(&self, track: Track) {
        let nothing = || DecodeError::Corrupt("there is no audio in it".into());
        self.send(EngineEvent::TrackFailed {
            entry: track.entry,
            position: track.start,
            error: track.error.unwrap_or_else(nothing),
        });
    }

    fn configure(&mut self, config: EngineConfig) {
        let old = std::mem::replace(&mut self.config, config);
        let output = |c: &EngineConfig| (c.device.clone(), c.mode, c.exclusive);
        if output(&old) != output(&self.config) {
            self.refused.clear();
        }
        let tone = tone(&self.config);
        if *self.tone != tone {
            self.tone = Arc::new(tone);
            self.retune = true;
        }
        let target = self.target_device().ok();
        if let Some(out) = &mut self.out {
            let moved = old.device != self.config.device && target.as_ref() != Some(&out.device.id);
            out.stale |= moved || out.exclusive != self.config.exclusive;
        }
        self.plan_again();
    }

    /// Checks the tracks already placed against a new configuration.
    fn plan_again(&mut self) {
        let current = self.timeline.current;
        for index in (current..self.timeline.tracks.len()).rev() {
            let Some(planned) = self.planned_again(index) else {
                continue;
            };
            let same = self
                .out
                .as_ref()
                .is_some_and(|out| out.format == planned.device);
            if same {
                self.retune |= self.timeline.tracks[index].plan != Some(planned);
            } else if index > current {
                self.lift(index);
            } else if let Some(out) = &mut self.out {
                out.stale = true;
            }
        }
    }

    /// The plan a placed track would get now.
    fn planned_again(&self, index: usize) -> Option<OutputPlan> {
        let track = self.timeline.tracks.get(index)?;
        track.place.as_ref()?;
        let out = self.out.as_ref()?;
        self.choose(&out.device, track.info?.format, track.gain)
            .ok()
    }

    /// Gives the placed tracks the plans that go with the new tone.
    fn adopt_plans(&mut self) {
        for index in self.timeline.current..self.timeline.tracks.len() {
            let planned = self.planned_again(index);
            let track = &mut self.timeline.tracks[index];
            if let (Some(planned), Some(place)) = (planned, &mut track.place) {
                track.plan = Some(planned);
                place.dither = planned.dither_bits;
            }
        }
    }

    fn device_changed(&mut self, event: DeviceEvent) {
        if event == DeviceEvent::ListChanged {
            self.refused.clear();
        }
        let target = self.target_device().ok();
        let devices = self.backend.devices();
        let Some(out) = &mut self.out else {
            return;
        };
        let id = &out.device.id;
        if event == DeviceEvent::Lost(id.clone())
            || devices.is_ok_and(|devices| devices.iter().all(|d| d.id != *id))
        {
            return self.device_failed(DeviceError::Gone);
        }
        let follows = self.config.device.is_none();
        let moved = follows && target.is_some_and(|target| target != *id);
        out.stale |= moved || event == DeviceEvent::FormatChanged(id.clone());
    }

    /// Stops where the device stopped. Going on somewhere else is up to the
    /// listener.
    fn device_failed(&mut self, error: DeviceError) {
        self.lift_current();
        self.out = None;
        if self.want == Want::Playing {
            self.want = Want::Paused;
        }
        if self.want == Want::Paused {
            self.send(EngineEvent::DeviceFailed(error));
        }
    }

    /// The frame of the timeline that the device takes next.
    fn now(&self) -> u64 {
        self.meter.at().max(self.timeline.begin)
    }

    /// Ends the current track early and forgets everything after it.
    fn leave_all(&mut self) {
        if let Some(track) = self.timeline.current().filter(|t| t.started) {
            let position = time_of(track.frame_at(self.now()), track.rate());
            self.send(EngineEvent::Ended {
                entry: track.entry,
                position,
                finished: false,
            });
        }
        self.timeline.clear();
        self.silence();
    }

    /// Takes the current track off the timeline, so that it is placed again
    /// from the frame the listener has got to.
    fn lift_current(&mut self) {
        // What a lost device still held was never heard.
        let heard = self.meter.heard();
        if let Some(track) = self.timeline.current_mut() {
            track.cue = track.frame_at(heard);
        }
        self.timeline.lift_all();
        self.silence();
    }

    /// Makes everything handed to the callback stale.
    fn silence(&mut self) {
        self.close_gate();
        self.wish.epoch += 1;
        self.meter.set_wish(self.wish);
        if let Some(writer) = self.writer.take() {
            self.horizon = self.horizon.max(writer.pos);
        }
        self.horizon = self.horizon.max(self.meter.at());
        self.queue.clear();
        self.live.clear();
        self.retune = false;
        self.retuned_until = 0;
    }

    fn close_gate(&mut self) {
        if self.wish.open {
            self.wished = Instant::now();
            self.wish.turn = self.wish.turn.wrapping_add(1);
        }
        self.wish.open = false;
        self.meter.set_wish(self.wish);
    }

    /// True once a closed gate has been followed by silence, and the last
    /// sound has left the device.
    fn is_settled(&self) -> bool {
        let running = self.out.as_ref().is_some_and(|out| out.running);
        let quiet = self.meter.is_quiet(self.wish) && self.meter.heard() == self.meter.at();
        !running || quiet || self.wished.elapsed() > HUNG
    }

    /// Removes what follows the current track, except what the device has
    /// begun to play already.
    fn drop_following(&mut self) {
        while self.timeline.tracks.len() > self.timeline.current + 1 {
            let last = self.timeline.tracks.len() - 1;
            if !self.lift(last) {
                break;
            }
            self.timeline.tracks.pop();
        }
    }

    /// Takes track `index`, the last one placed, off the timeline. False if
    /// the device has begun to play it.
    fn lift(&mut self, index: usize) -> bool {
        let Some(place) = &self.timeline.tracks[index].place else {
            return true;
        };
        let begin = place.begin;
        let fade = self.timeline.fade_of(index);
        let Some(cut) = self.cut(self.timeline.affected_from(index, fade), begin) else {
            return false;
        };
        self.timeline.tracks[index].place = None;
        self.write_from(cut);
        true
    }

    /// Gets ready for a change of the timeline from frame `affected` on, or
    /// from `latest` if the device is past that. The answer is where to write
    /// again from, None inside if nothing was written that far. None if the
    /// device is past `latest` too.
    fn cut(&mut self, affected: u64, latest: u64) -> Option<Option<u64>> {
        let Some(writer) = &mut self.writer else {
            return Some(None);
        };
        if writer.used() <= affected {
            writer.closed = false;
            return Some(None);
        }
        let near = self.meter.at();
        [affected, latest]
            .map(|frame| frame.min(writer.pos))
            .into_iter()
            .find(|frame| self.live.iter().all(|l| l.bounds.fence(*frame, near)))
            .map(Some)
    }

    fn write_from(&mut self, cut: Option<u64>) {
        let Some(frame) = cut else {
            return;
        };
        // It goes on in the tone heard up to there. A change of tone that was
        // to come later has to be made again.
        let mut before = self.live.iter().rev().filter(|l| l.bounds.start < frame);
        let tone = Arc::clone(before.next().map_or(&self.tone, |l| &l.tone));
        if tone != self.tone {
            self.retune = true;
            self.retuned_until = 0;
        }
        self.start_strand(frame, 0, true, tone);
    }

    /// From frame `start` on, new audio replaces what was written before.
    fn start_strand(&mut self, start: u64, fade: u32, abrupt: bool, tone: Arc<Tone>) {
        let Some(out) = &self.out else {
            return;
        };
        let rate = out.format.sample_rate;
        let room = frames_in(self.config.buffer.max(2 * HEAD_START), rate) + u64::from(rate) / 4;
        let (sink, audio) = RingBuffer::new(2 * room as usize);
        self.last_id += 1;
        let bounds = Arc::new(Bounds::new(start));
        self.live.push(Live {
            serial: self.last_id,
            bounds: Arc::clone(&bounds),
            tone: Arc::clone(&tone),
        });
        let strand = Strand {
            serial: self.last_id,
            epoch: self.wish.epoch,
            start,
            fade,
            abrupt,
            audio,
            bounds,
        };
        let writer = Writer::new(strand, sink, tone, rate);
        if let Some(mut old) = self.writer.replace(writer) {
            self.horizon = self.horizon.max(old.pos);
            self.queue.extend(old.strand.take());
        }
        self.queue.retain(|strand| strand.start < start);
    }

    /// Compares the device's progress with the timeline.
    fn observe(&mut self) {
        loop {
            let (at, heard) = (self.meter.at(), self.meter.heard());
            let next = self.timeline.tracks.get(self.timeline.current + 1);
            let next_begin = next.and_then(|t| t.place.as_ref()).map(|p| p.begin);
            let Some(track) = self.timeline.current_mut() else {
                return;
            };
            let begun = track.place.as_ref().is_some_and(|place| at > place.begin);
            if !begun {
                return;
            }
            if !track.started {
                track.started = true;
                let (entry, plan) = (track.entry, track.plan);
                if let Some(plan) = plan {
                    self.send(EngineEvent::Started { entry, plan });
                }
                continue;
            }
            let end = track.end();
            let left_at = match next_begin {
                Some(begin) if at > begin => begin,
                None if end.is_some_and(|end| at >= end && heard >= end) => at,
                _ => return self.ask_for_next(at),
            };
            self.finish_current(left_at);
            if next_begin.is_none() {
                return self.silence();
            }
        }
    }

    fn ask_for_next(&mut self, at: u64) {
        let Some(track) = self.timeline.current_mut().filter(|t| !t.asked_for_next) else {
            return;
        };
        let left = track.length();
        let left = left.map(|length| length.saturating_sub(track.frame_at(at)));
        if left.is_none_or(|left| left <= frames_in(NEXT_NEEDED, track.rate())) {
            track.asked_for_next = true;
            let after = track.entry;
            self.send(EngineEvent::NextNeeded { after });
        }
    }

    /// The current track is over; the one after it takes its place.
    fn finish_current(&mut self, left_at: u64) {
        let Some(track) = self.timeline.current_mut() else {
            return;
        };
        let (entry, started) = (track.entry, track.started);
        let position = if track.info.is_some() {
            time_of(track.frame_at(left_at), track.rate())
        } else {
            track.start
        };
        let error = track.error.take();
        let finished = error.is_none();
        if started && !track.asked_for_next {
            self.send(EngineEvent::NextNeeded { after: entry });
        }
        if let Some(error) = error {
            self.send(EngineEvent::TrackFailed {
                entry,
                position,
                error,
            });
        }
        if started {
            self.send(EngineEvent::Ended {
                entry,
                position,
                finished,
            });
        }
        self.timeline.current += 1;
        if self.timeline.current().is_none() {
            self.timeline.clear();
        }
    }

    /// Closes the difference between what is wanted and what is.
    fn step(&mut self) {
        self.collect();
        self.observe();
        self.settle();
        self.place_current();
        self.place_next();
        self.apply_tone();
        let ran_out = self.want != Want::Stopped && self.timeline.tracks.is_empty();
        if ran_out {
            self.want = Want::Stopped;
            self.settle();
        }
        // First the new marks, then the audio they are for.
        self.publish();
        self.fill();
        self.start_or_stop();
        self.order_samples();
        self.publish();
        if ran_out && let Some(since) = self.since {
            self.send(EngineEvent::Idle { since });
        }
    }

    /// Frees what the callback is done with, and samples nobody needs again.
    fn collect(&mut self) {
        let Some(out) = &mut self.out else {
            return;
        };
        while let Ok(strand) = out.retired.pop() {
            self.live.retain(|live| live.serial != strand.serial);
        }
        let rate = out.format.sample_rate;
        let needed = warm_up(&self.tone.eq, rate) + frames_in(SPLICE_AHEAD, rate);
        let heard = self.meter.heard().min(self.meter.at());
        if heard >= self.timeline.begin {
            self.timeline.trim(heard.saturating_sub(needed));
        }
    }

    /// Finishes what had to wait for silence.
    fn settle(&mut self) {
        let wants_sound = self.wants_sound();
        let Some(out) = &self.out else {
            return;
        };
        let stale = out.stale;
        if wants_sound {
            return;
        }
        self.close_gate();
        if !self.is_settled() {
            return;
        }
        if stale {
            if self.timeline.current().is_some_and(|t| t.place.is_some()) {
                self.lift_current();
            }
            self.out = None;
        }
        match self.want {
            Want::Stopped => self.out = None,
            Want::Paused => {
                if let Some(out) = self.out.as_mut().filter(|out| out.running) {
                    if let Err(error) = out.stream.stop() {
                        tracing::warn!(%error, "the output didn't stop cleanly");
                    }
                    out.running = false;
                }
            }
            Want::Playing => {}
        }
    }

    fn wants_sound(&self) -> bool {
        let usable = self.out.as_ref().is_some_and(|out| !out.stale);
        self.want == Want::Playing && usable && self.writer.is_some()
    }

    fn place_current(&mut self) {
        while let Some(track) = self.timeline.current() {
            if track.place.is_some() {
                return;
            }
            if track.done && track.is_empty() {
                // Only a file that is empty from its start on is a failure; a
                // seek past the end simply finishes it.
                if !track.started && track.error.is_none() && track.cue == 0 {
                    let track = self.timeline.tracks.remove(self.timeline.current);
                    self.track_failed(track);
                } else {
                    self.finish_current(0);
                }
                continue;
            }
            let (Some(info), Want::Playing) = (track.info, self.want) else {
                return;
            };
            // A device isn't opened for a file that may fail at once.
            if track.is_empty() {
                return;
            }
            let (cue, gain) = (track.cue, track.gain);
            match self.ready_output(info.format, gain) {
                Ok(None) => return,
                Ok(Some(planned)) => {
                    let begin = self.horizon + 1;
                    self.horizon = begin;
                    let kernel = self.kernel(planned);
                    self.timeline.start(begin, planned, kernel);
                    self.start_strand(begin, 0, cue == 0, Arc::clone(&self.tone));
                }
                Err(error) => return self.device_failed(error),
            }
        }
    }

    /// Opens the right device in the right format, unless it is open. None
    /// while the stream that is open still has to fall silent.
    fn ready_output(
        &mut self,
        source: SourceFormat,
        gain: f64,
    ) -> Result<Option<OutputPlan>, DeviceError> {
        let id = self.target_device()?;
        if let Some(out) = &self.out {
            if !out.stale && out.device.id == id && out.exclusive == self.config.exclusive {
                let planned = self.choose(&out.device, source, gain)?;
                if planned.device == out.format {
                    return Ok(Some(planned));
                }
            }
            if !self.is_settled() {
                return Ok(None);
            }
            self.out = None;
        }
        let devices = self.backend.devices()?;
        let device = devices.into_iter().find(|d| d.id == id);
        let device = device.ok_or(DeviceError::Gone)?;
        loop {
            let planned = self.choose(&device, source, gain)?;
            let mut opened = self.open(&device, planned.device);
            if let Err(DeviceError::FormatRefused(..)) = opened {
                opened = self.open(&device, planned.device);
            }
            match opened {
                Ok(out) => {
                    self.out = Some(out);
                    return Ok(Some(planned));
                }
                // The plan for the formats that are left is the best there is.
                Err(error @ DeviceError::FormatRefused(..)) => {
                    tracing::warn!(%error, "falling back to another format");
                    self.refused.push((id.clone(), planned.device));
                    if device
                        .formats
                        .iter()
                        .all(|f| self.refused.contains(&(id.clone(), *f)))
                    {
                        return Err(error);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn target_device(&self) -> Result<DeviceId, DeviceError> {
        match &self.config.device {
            Some(id) => Ok(id.clone()),
            None => self.backend.default_device()?.ok_or(DeviceError::Gone),
        }
    }

    /// The plan for `source` among the formats the device hasn't refused.
    fn choose(
        &self,
        device: &DeviceInfo,
        source: SourceFormat,
        gain: f64,
    ) -> Result<OutputPlan, DeviceError> {
        let is_refused = |format| self.refused.contains(&(device.id.clone(), format));
        let formats = device.formats.iter().copied();
        let formats: Vec<DeviceFormat> = formats.filter(|f| !is_refused(*f)).collect();
        let request = PlanRequest {
            source,
            device_formats: &formats,
            mode: self.config.mode,
            processing: gain != 1.0 || !self.tone.is_neutral(),
        };
        plan(request).map_err(|error| DeviceError::Other(error.to_string()))
    }

    fn open(&self, device: &DeviceInfo, format: DeviceFormat) -> Result<Output, DeviceError> {
        let (control, strands) = RingBuffer::new(STRANDS);
        let (used, retired) = RingBuffer::new(2 * STRANDS);
        let enough = frames_in(self.head_start(), format.sample_rate);
        let renderer = Renderer::new(
            Arc::clone(&self.meter),
            strands,
            used,
            self.this.clone(),
            format.sample_rate,
            enough,
        );
        let exclusive = self.config.exclusive;
        let stream = self.backend.open(&device.id, format, exclusive, renderer)?;
        self.meter.set_latency(stream.latency_frames());
        Ok(Output {
            stream,
            device: device.clone(),
            format,
            exclusive,
            control,
            retired,
            running: false,
            stale: false,
        })
    }

    fn head_start(&self) -> Duration {
        HEAD_START.min(self.config.buffer / 2)
    }

    fn kernel(&mut self, planned: OutputPlan) -> Option<Arc<Kernel>> {
        let (from, to) = planned.resample?;
        let known = self.kernels.iter().find(|k| (k.from, k.to) == (from, to));
        if let Some(kernel) = known {
            return Some(Arc::clone(kernel));
        }
        let kernel = Arc::new(Kernel::new(from, to));
        // The two last used cover any album; more would only take up memory.
        self.kernels.truncate(1);
        self.kernels.insert(0, Arc::clone(&kernel));
        Some(kernel)
    }

    /// The first track after the current one that has no place yet, and what
    /// plays it if it can go on without opening the device again. None inside
    /// when it can't or that isn't known.
    fn following(&self) -> Option<(usize, Option<OutputPlan>)> {
        let after = self.timeline.current + 1;
        let tracks = self.timeline.tracks.iter().enumerate().skip(after);
        let (index, track) = tracks.into_iter().find(|(_, t)| t.place.is_none())?;
        let out = self.out.as_ref().filter(|out| !out.stale);
        let planned = out.zip(track.info).and_then(|(out, info)| {
            let planned = self.choose(&out.device, info.format, track.gain).ok()?;
            (planned.device == out.format).then_some(planned)
        });
        Some((index, planned))
    }

    fn place_next(&mut self) {
        while let Some((index, Some(planned))) = self.following() {
            let (before, track) = (
                &self.timeline.tracks[index - 1],
                &self.timeline.tracks[index],
            );
            let Some((end, place)) = before.end().zip(before.place.as_ref()) else {
                return;
            };
            if track.is_empty() {
                return;
            }
            let rate = planned.device.sample_rate;
            let length = track.length().unwrap_or(u64::MAX);
            let length = time_of(length.saturating_sub(track.cue), track.rate());
            let wanted = frames_in(track.fade_in.min(length / 2), rate);
            let earliest = place.begin.max(self.now() + frames_in(SPLICE_AHEAD, rate));
            let fade = wanted.min(end.saturating_sub(earliest));
            let affected = self.timeline.affected_from(index, fade);
            let Some(cut) = self.cut(affected, end - fade) else {
                return;
            };
            let kernel = self.kernel(planned);
            self.timeline.follow(index, fade, planned, kernel);
            self.write_from(cut);
        }
    }

    /// Brings a changed tone to the listener without waiting for the ring to
    /// play out.
    fn apply_tone(&mut self) {
        if self.retune {
            // A strand that was only just begun has to reach the change.
            self.fill();
        }
        let (Some(out), Some(writer), true) = (&self.out, &self.writer, self.retune) else {
            self.retune &= self.writer.is_some();
            return;
        };
        let now = self.now();
        let tone = Arc::clone(&self.tone);
        if !out.running {
            let track = self.timeline.current();
            let fresh = now == self.timeline.begin && track.is_some_and(|t| t.cue == 0);
            // Nobody listens, so the same place simply starts anew.
            self.silence();
            self.adopt_plans();
            self.start_strand(now, 0, fresh, tone);
        } else if now >= self.retuned_until || self.meter.is_starved() {
            let rate = out.format.sample_rate;
            let fade = frames_in(SPLICE_FADE, rate);
            let latest = writer.pos.saturating_sub(fade);
            let mut start = (now + frames_in(SPLICE_AHEAD, rate)).min(latest).max(now);
            // Another change of strand must not fall into the crossfade.
            let mut others: Vec<u64> = self.live.iter().map(|l| l.bounds.start).collect();
            others.sort_unstable();
            for other in others {
                if (start..start + fade).contains(&other) {
                    start = other + 1;
                }
            }
            // Every frame before it has to have been written.
            let start = start.min(writer.pos);
            self.adopt_plans();
            self.start_strand(start, fade as u32, false, tone);
            self.retune = false;
            self.retuned_until = start + fade;
        }
    }

    fn fill(&mut self) {
        let now = self.now();
        let threshold = self.head_start() + Duration::from_millis(100);
        let may_join = match self.following() {
            Some((index, planned)) => {
                let unknown = self.timeline.tracks[index].info.is_none();
                planned.is_some() || unknown
            }
            None => true,
        };
        let (Some(out), Some(writer)) = (&mut self.out, &mut self.writer) else {
            return;
        };
        let rate = out.format.sample_rate;
        let buffer = buffer(&self.config, writer, rate);
        let ahead = |writer: &Writer| writer.pos.saturating_sub(now);
        // While the tone is about to change, more of the old one is no use.
        let is_low = !self.retune && ahead(writer) < buffer / 4 * 3;
        if is_low || writer.strand.is_some() {
            writer.produce(&self.timeline, now + buffer);
        }
        let last_is_done = self.timeline.end().is_some();
        if !writer.closed
            && last_is_done
            && (!may_join || ahead(writer) < frames_in(threshold, rate))
        {
            writer.closed = true;
            writer.produce(&self.timeline, now + buffer);
        }
        self.horizon = self.horizon.max(writer.pos);
        self.queue.extend(writer.strand.take());
    }

    fn start_or_stop(&mut self) {
        if !self.wants_sound() {
            return;
        }
        let now = self.now();
        let head_start = self.head_start();
        let (Some(out), Some(writer)) = (&mut self.out, &self.writer) else {
            return;
        };
        while let Some(strand) = self.queue.pop_front() {
            if let Err(rtrb::PushError::Full(strand)) = out.control.push(strand) {
                self.queue.push_front(strand);
                break;
            }
        }
        if !self.wish.open {
            self.wish.open = true;
            self.meter.set_wish(self.wish);
        }
        let ready = writer.pos.saturating_sub(now) >= frames_in(head_start, out.format.sample_rate);
        if !out.running && (ready || writer.closed) {
            match out.stream.start() {
                Ok(()) => out.running = true,
                Err(error) => self.device_failed(error),
            }
        }
    }

    /// Tells the decoders how far to go.
    fn order_samples(&mut self) {
        let position = self.writer.as_ref().map(|w| w.pos);
        let mut fade = Duration::ZERO;
        for index in (self.timeline.current..self.timeline.tracks.len()).rev() {
            let track = &mut self.timeline.tracks[index];
            if track.info.is_some() {
                let rate = track.rate();
                let from = position.map_or(track.cue, |pos| track.frame_at(pos));
                // The end has to be known before a crossfade into the next
                // track can begin.
                let ahead = self.config.buffer + DECODE_AHEAD + fade;
                let until = from.saturating_add(frames_in(ahead, rate));
                track.feeder.allow(until, u64::from(rate) / 2);
            }
            fade = track.fade_in;
        }
    }

    fn state(&self) -> PlayState {
        match self.want {
            Want::Stopped => PlayState::Stopped,
            Want::Paused => PlayState::Paused,
            Want::Playing => {
                let (Some(out), Some(writer)) = (&self.out, &self.writer) else {
                    return PlayState::Buffering;
                };
                let enough = frames_in(self.head_start(), out.format.sample_rate);
                let ahead = writer.pos.saturating_sub(self.now());
                let short = self.meter.is_starved() && ahead < enough && !writer.closed;
                if out.running && !short {
                    PlayState::Playing
                } else {
                    PlayState::Buffering
                }
            }
        }
    }

    fn publish(&mut self) {
        let state = self.state();
        let tracks = &self.timeline.tracks;
        let is_placed = self.timeline.current().is_some_and(|t| t.place.is_some());
        let marks: Vec<Mark> = if is_placed {
            let device = self.out.as_ref().map_or(1, |out| out.format.sample_rate);
            tracks
                .iter()
                .filter_map(|t| Mark::placed(t, device))
                .collect()
        } else {
            self.timeline
                .current()
                .map(Mark::waiting)
                .into_iter()
                .collect()
        };
        self.board.publish(Published { state, marks });
        if state != self.shown {
            self.shown = state;
            self.send(EngineEvent::StateChanged(state));
        }
    }

    /// When to look again if no message arrives first. None while nothing
    /// will happen by itself.
    fn next_wake(&mut self) -> Option<Duration> {
        let out = self.out.as_ref()?;
        if !out.running {
            return None;
        }
        if !self.wants_sound() {
            // Even if it has gone quiet by now, `settle` hasn't seen that.
            let waits_for_silence = self.want != Want::Playing
                || out.stale
                || self.timeline.current().is_some_and(|t| !t.is_empty());
            return waits_for_silence.then_some(POLL);
        }
        let writer = self.writer.as_ref()?;
        let changing = self.retune || !self.queue.is_empty();
        let rate = out.format.sample_rate;
        let now = self.now();
        let left = writer.pos.saturating_sub(now);
        let buffer = buffer(&self.config, writer, rate);

        let mut frames = Vec::with_capacity(6);
        // Refill at half; if there is nothing to refill with, see it run dry.
        frames.push(if left > buffer / 2 {
            left - buffer / 2
        } else {
            left
        });
        if !writer.closed && self.timeline.end().is_some() {
            let threshold = self.head_start() + Duration::from_millis(100);
            frames.push(left.saturating_sub(frames_in(threshold, rate)));
        }
        let latency = self.meter.at().saturating_sub(self.meter.heard());
        for track in self.timeline.tracks.iter().skip(self.timeline.current) {
            if let Some(place) = track.place.as_ref().filter(|_| !track.started) {
                frames.push(place.begin.saturating_sub(now) + 1);
            }
            frames.extend(track.end().map(|end| end.saturating_sub(now) + latency));
        }
        if let Some(track) = self.timeline.current().filter(|t| !t.asked_for_next)
            && let Some(length) = track.length()
        {
            let left = time_of(length.saturating_sub(track.frame_at(now)), track.rate());
            frames.push(frames_in(left.saturating_sub(NEXT_NEEDED), rate));
        }
        let soonest = frames.into_iter().min().unwrap_or(left);
        let wait = time_of(soonest, rate) + Duration::from_millis(1);
        if changing {
            return Some(POLL.min(wait));
        }
        // Starved, only new samples help, and those come with a message.
        if self.shown == PlayState::Buffering {
            return None;
        }
        if now != self.seen_at {
            self.seen_at = now;
            self.moved = Instant::now();
        }
        // A device that takes nothing is looked at less and less often.
        let pause = (self.moved.elapsed() / 2).clamp(POLL, LONGEST_POLL);
        Some(wait.max(pause))
    }
}

/// How many frames to keep ahead of the device. A ring made for a shorter
/// buffer can't hold more than it could before.
fn buffer(config: &EngineConfig, writer: &Writer, rate: u32) -> u64 {
    frames_in(config.buffer.max(HEAD_START), rate).min(writer.capacity())
}

fn tone(config: &EngineConfig) -> Tone {
    let volume = f64::from(config.volume);
    Tone {
        eq: config.eq.clone(),
        volume: if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            1.0
        },
    }
}

#[cfg(test)]
mod tests;
