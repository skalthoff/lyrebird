//! Parametric EQ on the host, for curves the headphones' own five bands
//! can't hold.

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BandKind {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub kind: BandKind,
    pub hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EqCurve {
    pub preamp_db: f64,
    pub bands: Vec<Band>,
}

impl EqCurve {
    /// True when the curve changes nothing, so the engine can skip it.
    pub fn is_flat(&self) -> bool {
        todo!()
    }

    /// The preamp that keeps the curve's loudest point at or below 0 dB.
    pub fn safe_preamp_db(&self, _sample_rate: u32) -> f64 {
        todo!()
    }

    /// Response at `hz`, preamp included.
    pub fn response_db(&self, _hz: f64, _sample_rate: u32) -> f64 {
        todo!()
    }
}

/// Stereo, interleaved. Keeps its state across `process` calls, so a gapless
/// join runs through it as one stream.
pub struct Equalizer {}

impl Equalizer {
    pub fn new(_curve: &EqCurve, _sample_rate: u32) -> Self {
        todo!()
    }

    pub fn process(&mut self, _interleaved: &mut [f64]) {
        todo!()
    }
}
