//! The real-time side. Everything here runs in the device's callback.
//!
//! Rules: no allocation or free, no locks, no logging, no system calls, no
//! unbounded loops, no panics.

/// Moves finished frames from the ring to the device.
pub struct Renderer {}

impl Renderer {
    /// Fills `out` (interleaved stereo). Writes silence for what isn't there
    /// and counts it as an underrun only while audio was expected.
    pub fn render(&mut self, _out: &mut [f32]) {
        todo!()
    }
}
