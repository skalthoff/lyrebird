//! Loudness and the limiter that makes a boost safe.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Loudness {
    /// Leave the level alone. The default, because anything else rules out
    /// bit-exact output.
    #[default]
    Off,
    Track,
    /// Albums keep their inner dynamics.
    Album,
}

/// dB to apply for `mode`: album gain falls back to track gain, and the
/// result is held to a sane range.
pub fn gain_db(_mode: Loudness, _track_db: Option<f32>, _album_db: Option<f32>) -> f32 {
    todo!()
}

/// A look-ahead limiter with a true-peak ceiling. Transparent, sample for
/// sample apart from its fixed delay, while the signal stays below it.
pub struct Limiter {}

impl Limiter {
    pub fn new(_sample_rate: u32, _ceiling_db: f64) -> Self {
        todo!()
    }

    /// Frames of delay, constant for the limiter's life.
    pub fn latency_frames(&self) -> usize {
        todo!()
    }

    pub fn process(&mut self, _interleaved: &mut [f64]) {
        todo!()
    }
}
