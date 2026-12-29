//! Core Audio, through a direct IOProc, and the dongle's USB interface.
//!
//! What can be decided without calling the system is in `formats`, `switch`
//! and `io`, which are tested on every platform.

#[cfg(target_os = "macos")]
mod backend;
#[cfg(target_os = "macos")]
mod device;
mod formats;
#[cfg(target_os = "macos")]
pub mod hid;
mod io;
#[cfg(target_os = "macos")]
mod property;
mod switch;

#[cfg(target_os = "macos")]
pub use backend::CoreAudio;
#[cfg(target_os = "macos")]
use backend::Events;
