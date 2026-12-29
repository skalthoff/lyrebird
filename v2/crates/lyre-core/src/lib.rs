//! Joins the engine, the library and the server behind one facade.
//!
//! Each kind of state has one owner: the player task owns the queue and the
//! engine, the sync task owns what is known about the server's catalogue, and
//! the library file owns everything a screen shows.

pub mod core;
pub mod outbox;
pub mod player;
pub mod queue;
pub mod report;
pub mod settings;
pub mod sync;

pub use crate::core::{Core, CoreConfig, CoreError, Event, Observer};
pub use player::{NowPlaying, SignalPath, Verdict};
pub use queue::{Queue, Repeat, Row};
pub use settings::Settings;
pub use sync::SyncPhase;
