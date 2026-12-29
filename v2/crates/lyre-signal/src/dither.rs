//! Rounds to the device's depth with TPDF dither.

/// Seeded, so a test can expect exact output.
pub struct Dither {}

impl Dither {
    pub fn new(_bits: u8, _seed: u64) -> Self {
        todo!()
    }

    /// Writes samples that are exact multiples of one step at the depth.
    pub fn process(&mut self, _input: &[f64], _output: &mut [f32]) {
        todo!()
    }
}
