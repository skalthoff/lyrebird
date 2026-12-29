//! The output side of this particular setup: an HDB 630 on a MacBook Pro.
//!
//! `route` says what a device is and what it can honestly claim. `dongle`
//! decodes the BTD 700's own report of its radio link. `coreaudio` talks to
//! macOS: the devices, and the dongle's USB interface. It is the only module
//! with unsafe code, and exists only on macOS.

pub mod dongle;
pub mod route;

// Tests build the parts that don't call macOS everywhere.
#[cfg(any(target_os = "macos", test))]
#[allow(unsafe_code)]
pub mod coreaudio;

pub use route::{Link, Route, RouteKind};
