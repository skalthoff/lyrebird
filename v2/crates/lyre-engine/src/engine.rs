//! The worker and the handle that controls it.

use std::sync::Arc;
use std::time::Duration;

use lyre_signal::eq::EqCurve;
use lyre_signal::{OutputMode, OutputPlan, SourceFormat};

use crate::device::{DeviceId, OutputBackend};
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
    TrackFailed {
        entry: EntryId,
        error: DecodeError,
    },
    DeviceFailed(DeviceError),
    /// The queue ran out.
    Idle,
}

/// Commands return at once; results arrive as events, in order, on one
/// engine-owned thread.
pub struct Engine {}

impl Engine {
    pub fn new(
        _backend: Arc<dyn OutputBackend>,
        _config: EngineConfig,
        _on_event: Box<dyn Fn(EngineEvent) + Send>,
    ) -> Self {
        todo!()
    }

    /// Replaces whatever is playing.
    pub fn play(&self, _track: TrackLoad) {
        todo!()
    }

    /// Sets or clears the track that follows the current one. Replacing it
    /// takes effect even when part of the old one is already in the buffer,
    /// as long as its first frame hasn't reached the device.
    pub fn set_next(&self, _track: Option<TrackLoad>) {
        todo!()
    }

    pub fn pause(&self) {
        todo!()
    }

    pub fn resume(&self) {
        todo!()
    }

    pub fn seek(&self, _to: Duration) {
        todo!()
    }

    pub fn stop(&self) {
        todo!()
    }

    /// Applies without losing the position. Reopens the device only if the
    /// plan changes.
    pub fn configure(&self, _config: EngineConfig) {
        todo!()
    }

    pub fn snapshot(&self) -> Snapshot {
        todo!()
    }
}
