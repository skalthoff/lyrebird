//! The handle that controls the worker, and what both exchange.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::Sender;

use lyre_signal::eq::EqCurve;
use lyre_signal::{OutputMode, OutputPlan, SourceFormat};

use crate::device::{DeviceId, OutputBackend};
use crate::feed::time_of;
use crate::render::Meter;
use crate::timeline::Track;
use crate::worker::{Msg, Worker};
use crate::{DeviceError, MediaSource, decode::DecodeError};

/// Names one play of one queue row, so a late answer for an old row can't be
/// mistaken for the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(pub u64);

pub struct TrackLoad {
    pub entry: EntryId,
    pub source: Box<dyn MediaSource>,
    pub extension: Option<String>,
    /// Loudness already resolved by the caller; 0 changes nothing.
    pub gain_db: f32,
    pub start: Duration,
    /// Zero joins gaplessly to the track before; otherwise the length of an
    /// equal-power crossfade into this one.
    pub fade_in: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    /// None follows the system's default device.
    pub device: Option<DeviceId>,
    pub mode: OutputMode,
    pub exclusive: bool,
    pub eq: EqCurve,
    /// Linear, 0 to 1. Exactly 1 leaves samples alone.
    pub volume: f32,
    /// How much finished audio to keep ahead of the device.
    pub buffer: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            device: None,
            mode: OutputMode::MatchSource,
            exclusive: false,
            eq: EqCurve::default(),
            volume: 1.0,
            buffer: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    #[default]
    Stopped,
    /// Waiting for bytes; the position stands still.
    Buffering,
    Playing,
    Paused,
}

/// Cheap to read at any rate. Never blocks the worker or the callback.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Snapshot {
    pub entry: Option<EntryId>,
    pub state: PlayState,
    /// What the listener hears now, with the device's latency taken off.
    pub position: Duration,
    pub duration: Option<Duration>,
    pub source: Option<SourceFormat>,
    pub plan: Option<OutputPlan>,
    pub underruns: u64,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    /// The first frame of `entry` reached the device. After a gapless join
    /// this is the only sign that the track changed.
    Started {
        entry: EntryId,
        plan: OutputPlan,
    },
    /// `entry` stopped being the current track. `finished` is false when it
    /// was replaced or stopped, and `position` is where it was left.
    Ended {
        entry: EntryId,
        position: Duration,
        finished: bool,
    },
    /// The next track is needed soon; answer with `Engine::set_next`.
    NextNeeded {
        after: EntryId,
    },
    StateChanged(PlayState),
    /// If it was the current track, playback goes on with the next one.
    TrackFailed {
        entry: EntryId,
        /// How far it got.
        position: Duration,
        error: DecodeError,
    },
    DeviceFailed(DeviceError),
    /// Nothing is left of what `Engine::play` began with `since` and
    /// `Engine::set_next` added.
    Idle {
        since: EntryId,
    },
}

/// Commands return at once; results arrive as events, in order, on one
/// engine-owned thread.
pub struct Engine {
    worker: Sender<Msg>,
    board: Arc<Board>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn new(
        backend: Arc<dyn OutputBackend>,
        config: EngineConfig,
        on_event: Box<dyn Fn(EngineEvent) + Send>,
    ) -> Self {
        let (worker, inbox) = crossbeam_channel::unbounded();
        let (events, received) = crossbeam_channel::unbounded();
        // A slow listener must not hold up the audio, so it gets a thread of
        // its own. It ends when the worker does.
        thread::spawn(move || received.into_iter().for_each(on_event));
        let devices = worker.clone();
        backend.on_event(Box::new(move |event| {
            let _ = devices.send(Msg::Device(event));
        }));
        let board = Arc::new(Board::default());
        let channel = (worker.clone(), inbox);
        let task = Worker::new(backend, config, channel, events, Arc::clone(&board));
        Self {
            worker,
            board,
            thread: Some(thread::spawn(move || task.run())),
        }
    }

    /// Replaces whatever is playing.
    pub fn play(&self, track: TrackLoad) {
        self.send(Msg::Play(track));
    }

    /// Sets or clears the track that follows the current one. Replacing it
    /// takes effect even when part of the old one is already in the buffer,
    /// as long as its first frame hasn't reached the device. Does nothing
    /// while no track is current.
    pub fn set_next(&self, track: Option<TrackLoad>) {
        self.send(Msg::SetNext(track));
    }

    pub fn pause(&self) {
        self.send(Msg::Pause);
    }

    pub fn resume(&self) {
        self.send(Msg::Resume);
    }

    pub fn seek(&self, to: Duration) {
        self.send(Msg::Seek(to));
    }

    pub fn stop(&self) {
        self.send(Msg::Stop);
    }

    /// Applies without losing the position. Reopens the device only if the
    /// plan changes.
    pub fn configure(&self, config: EngineConfig) {
        self.send(Msg::Configure(config));
    }

    pub fn snapshot(&self) -> Snapshot {
        self.board.read()
    }

    /// The same for one track, whether it is heard yet or not. None when the
    /// engine doesn't have it, or not any more.
    pub fn snapshot_of(&self, entry: EntryId) -> Option<Snapshot> {
        self.board.read_track(entry)
    }

    /// How often the worker has woken up so far. Stands still while nothing
    /// plays.
    pub fn wake_ups(&self) -> u64 {
        self.board.wake_ups.load(Ordering::Relaxed)
    }

    fn send(&self, message: Msg) {
        let _ = self.worker.send(message);
    }
}

impl Drop for Engine {
    /// Returns once the device is released.
    fn drop(&mut self) {
        self.send(Msg::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Where the worker leaves what `Engine::snapshot` reads.
#[derive(Default)]
pub(crate) struct Board {
    pub meter: Arc<Meter>,
    /// Held only to copy or replace the pointer.
    published: Mutex<Arc<Published>>,
    wake_ups: AtomicU64,
}

#[derive(Default, PartialEq)]
pub(crate) struct Published {
    pub state: PlayState,
    /// In the order they play.
    pub marks: Vec<Mark>,
}

/// Where a track lies on the timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Mark {
    entry: EntryId,
    from: u64,
    until: u64,
    /// Used until the file is open and `first` means something.
    start: Duration,
    /// The file's frame at `from`.
    first: u64,
    device_rate: u32,
    source: Option<SourceFormat>,
    duration: Option<Duration>,
    plan: Option<OutputPlan>,
}

impl Mark {
    pub fn placed(track: &Track, device_rate: u32) -> Option<Self> {
        let begin = track.place.as_ref()?.begin;
        Some(Self {
            from: begin,
            until: track.end().unwrap_or(u64::MAX),
            first: track.frame_at(begin),
            device_rate,
            ..Self::waiting(track)
        })
    }

    pub fn waiting(track: &Track) -> Self {
        let rate = track.rate();
        let length = track.info.and_then(|info| info.estimate);
        Self {
            entry: track.entry,
            from: 0,
            until: 0,
            start: track.start,
            first: track.cue,
            device_rate: rate,
            source: track.info.map(|info| info.format),
            duration: length.map(|frames| time_of(frames, rate)),
            plan: track.plan,
        }
    }

    fn position(&self, heard: u64) -> Duration {
        let Some(source) = self.source else {
            return self.start;
        };
        let played = heard.clamp(self.from, self.until) - self.from;
        let frames = u128::from(played) * u128::from(source.sample_rate);
        let frames = (frames / u128::from(self.device_rate)) as u64;
        time_of(self.first + frames, source.sample_rate)
    }
}

impl Board {
    pub fn count_wake_up(&self) {
        self.wake_ups.fetch_add(1, Ordering::Relaxed);
    }

    pub fn publish(&self, published: Published) {
        let published = Arc::new(published);
        let mut shared = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *shared = published;
    }

    fn read(&self) -> Snapshot {
        let (published, heard) = self.latest();
        let marks = &published.marks;
        let mark = marks
            .iter()
            .rev()
            .find(|m| m.from <= heard)
            .or(marks.first());
        self.describe(published.state, mark, heard)
    }

    fn read_track(&self, entry: EntryId) -> Option<Snapshot> {
        let (published, heard) = self.latest();
        let mark = published.marks.iter().find(|m| m.entry == entry)?;
        Some(self.describe(published.state, Some(mark), heard))
    }

    fn latest(&self) -> (Arc<Published>, u64) {
        let shared = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let published = Arc::clone(&shared);
        drop(shared);
        (published, self.meter.heard())
    }

    fn describe(&self, state: PlayState, mark: Option<&Mark>, heard: u64) -> Snapshot {
        let track = mark.map(|mark| Snapshot {
            entry: Some(mark.entry),
            position: mark.position(heard),
            duration: mark.duration,
            source: mark.source,
            plan: mark.plan,
            ..Snapshot::default()
        });
        Snapshot {
            state,
            underruns: self.meter.underruns(),
            ..track.unwrap_or_default()
        }
    }
}
