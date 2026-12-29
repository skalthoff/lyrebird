//! Symphonia and libopus behind one interface, with encoder delay and padding
//! trimmed so that every codec joins cleanly.

use lyre_signal::SourceFormat;

use crate::MediaSource;

#[derive(Debug, Clone, thiserror::Error)]
pub enum DecodeError {
    #[error("this file's format is not supported: {0}")]
    Unsupported(String),
    #[error("reading the track failed: {0}")]
    Io(String),
    #[error("the file is damaged: {0}")]
    Corrupt(String),
}

pub struct Decoder {}

impl Decoder {
    /// `extension` is a hint, such as "flac".
    pub fn open(
        _source: Box<dyn MediaSource>,
        _extension: Option<&str>,
    ) -> Result<Self, DecodeError> {
        todo!()
    }

    pub fn format(&self) -> SourceFormat {
        todo!()
    }

    /// Frames after trimming, when the file says.
    pub fn total_frames(&self) -> Option<u64> {
        todo!()
    }

    /// Appends interleaved stereo samples and returns the frames added; 0 at
    /// the end. Integer samples scale by 2^(bits-1), so they convert back
    /// exactly. Mono is doubled; more than two channels are folded down.
    pub fn next(&mut self, _out: &mut Vec<f64>) -> Result<usize, DecodeError> {
        todo!()
    }

    /// Lands on exactly `frame`, or at the end, and returns where it landed.
    pub fn seek(&mut self, _frame: u64) -> Result<u64, DecodeError> {
        todo!()
    }
}
