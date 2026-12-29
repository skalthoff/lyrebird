//! The output side of this particular setup: an HDB 630 on a MacBook Pro.
//!
//! `route` says what a device is and what it can honestly claim. `dongle`
//! reads the BTD 700's own report of its radio link. `coreaudio` drives the
//! device; it is the only module with unsafe code, and exists only on macOS.

pub mod dongle;
pub mod route;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod coreaudio;

pub use route::{Link, Route, RouteKind};
