//! Chooses the device format for a track.
//!
//! The headphones don't accept every rate at every depth. An owner's Audio
//! MIDI Setup lists the HDB 630 over USB as 44.1 kHz at 16 bits only, 48 kHz
//! at 16 or 24 and 96 kHz at 24 only. So "switch to the file's rate" alone
//! would cut a 24-bit 44.1 kHz file to 16 bits without saying so. The format
//! list always comes from the device at run time; nothing here hard-codes it.

/// What the decoder produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceFormat {
    pub sample_rate: u32,
    /// None for lossy codecs, whose decoded samples have no fixed depth.
    pub bits: Option<u8>,
}

/// One physical format a device offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeviceFormat {
    pub sample_rate: u32,
    pub bits: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Follow each track where the device can carry it unchanged.
    MatchSource,
    /// Hold one rate at the device's greatest depth. Never reconfigures, so
    /// albums that mix rates stay gapless.
    Fixed(u32),
}

#[derive(Debug, Clone, Copy)]
pub struct PlanRequest<'a> {
    pub source: SourceFormat,
    pub device_formats: &'a [DeviceFormat],
    pub mode: OutputMode,
    /// True when EQ, loudness, a fade or software volume will change samples.
    pub processing: bool,
}

/// What reaches the device, stated so the UI can show it without guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fidelity {
    /// Every decoded sample reaches the device unchanged.
    BitExact,
    /// Same rate, but the samples were changed: processing, or a lossy source
    /// rounded to the device's depth.
    SameRate,
    /// The rate was converted.
    Resampled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputPlan {
    pub device: DeviceFormat,
    /// (from, to) when the rate changes.
    pub resample: Option<(u32, u32)>,
    /// Depth to dither to; None when nothing is rounded.
    pub dither_bits: Option<u8>,
    pub fidelity: Fidelity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// The device lists no usable format.
    NoFormats,
}

pub fn plan(_request: PlanRequest<'_>) -> Result<OutputPlan, PlanError> {
    todo!()
}
