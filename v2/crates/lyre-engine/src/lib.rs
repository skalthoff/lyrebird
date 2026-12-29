//! The playback engine: one worker thread, one continuous frame timeline.
//!
//! Each track is decoded on a thread of its own. The worker lays the tracks
//! end to end on the timeline, converts and processes them, and writes
//! finished frames to a lock-free ring. The device's callback only copies out
//! of the ring. The next track goes into the same stream, so a gapless join is
//! simply the next frame, never a second player started from a callback.
//!
//! Position is counted in frames the device has taken, so a stall or an
//! underrun never moves it.

#![allow(clippy::disallowed_types)]

mod chain;
pub mod decode;
pub mod device;
pub mod engine;
mod feed;
pub mod render;
mod resample;
pub mod sim;
mod timeline;
mod worker;

pub use device::{
    DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputBackend, OutputStream, Transport,
};
pub use engine::{Engine, EngineConfig, EngineEvent, EntryId, PlayState, Snapshot, TrackLoad};
pub use render::Renderer;
/// Where a track's bytes come from. Reads may block on the network; only the
/// track's own decode thread calls them.
pub use symphonia::core::io::MediaSource;
