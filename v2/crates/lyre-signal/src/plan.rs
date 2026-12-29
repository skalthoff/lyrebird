//! Chooses the device format for a track.
//!
//! The headphones don't accept every rate at every depth. An owner's Audio
//! MIDI Setup lists the HDB 630 over USB as 44.1 kHz at 16 bits only, 48 kHz
//! at 16 or 24 and 96 kHz at 24 only. So "switch to the file's rate" alone
//! would cut a 24-bit 44.1 kHz file to 16 bits without saying so. The format
//! list always comes from the device at run time; nothing here hard-codes it.

use std::cmp::Reverse;
use std::fmt;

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
    /// Same rate, but the samples were changed: processing, or a source that
    /// is lossy or too deep, rounded to the device's depth.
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

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFormats => f.write_str("the output device lists no usable format"),
        }
    }
}

impl std::error::Error for PlanError {}

/// The deepest samples that reach a device unchanged: they travel as `f32`,
/// which holds every 24-bit value but not every 32-bit one.
const CARRIED_BITS: u8 = 24;

/// Changed samples are always dithered, at 24 bits too. The noise is far below
/// hearing there, and it means the engine does the rounding, not whatever
/// converts to integers further down.
pub fn plan(request: PlanRequest<'_>) -> Result<OutputPlan, PlanError> {
    let source = request.source;
    let device = match request.mode {
        OutputMode::MatchSource => match_source(&request),
        OutputMode::Fixed(rate) => usable(request.device_formats).max_by_key(|f| {
            let distance = f.sample_rate.abs_diff(rate);
            (Reverse(distance), f.sample_rate, f.bits)
        }),
    }
    .ok_or(PlanError::NoFormats)?;

    let same_rate = device.sample_rate == source.sample_rate;
    let carried = device.bits.min(CARRIED_BITS);
    let fits = source.bits.is_some_and(|bits| bits <= carried);
    let exact = same_rate && fits && !request.processing;
    Ok(OutputPlan {
        device,
        resample: (!same_rate).then_some((source.sample_rate, device.sample_rate)),
        dither_bits: (!exact).then_some(carried),
        fidelity: match (exact, same_rate) {
            (true, _) => Fidelity::BitExact,
            (false, true) => Fidelity::SameRate,
            (false, false) => Fidelity::Resampled,
        },
    })
}

fn usable(formats: &[DeviceFormat]) -> impl Iterator<Item = DeviceFormat> + '_ {
    let usable = |f: &DeviceFormat| f.sample_rate > 0 && f.bits >= 16;
    formats.iter().copied().filter(usable)
}

fn match_source(request: &PlanRequest<'_>) -> Option<DeviceFormat> {
    let rate = request.source.sample_rate;
    let formats = || usable(request.device_formats);

    if let (Some(bits), false) = (request.source.bits, request.processing) {
        let exact = formats()
            .filter(|f| f.sample_rate == rate && f.bits >= bits)
            .min_by_key(|f| f.bits);
        if exact.is_some() {
            return exact;
        }
    }

    // From here on samples get rounded, so only the depths that make the
    // rounding inaudible count, or the best there is on a 16-bit device.
    let ample = formats().map(|f| f.bits).max()?.min(CARRIED_BITS);
    let deep = || formats().filter(move |f| f.bits >= ample);

    let own_rate = || deep().filter(|f| f.sample_rate == rate);
    let kept = if request.processing {
        own_rate().max_by_key(|f| f.bits)
    } else {
        own_rate().min_by_key(|f| f.bits)
    };
    if kept.is_some() {
        return kept;
    }

    let highest = deep().max_by_key(|f| (f.sample_rate, f.bits))?;
    let related = if rate > highest.sample_rate {
        // A related rate converts no better than another, so it isn't worth
        // giving up half of what the device can carry.
        deep()
            .filter(|f| rate.is_multiple_of(f.sample_rate))
            .filter(|f| u64::from(f.sample_rate) * 2 > u64::from(highest.sample_rate))
            .max_by_key(|f| (f.sample_rate, f.bits))
    } else {
        deep()
            .filter(|f| f.sample_rate.is_multiple_of(rate))
            .min_by_key(|f| (f.sample_rate, Reverse(f.bits)))
    };
    Some(related.unwrap_or(highest))
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn at(sample_rate: u32, bits: u8) -> DeviceFormat {
        DeviceFormat { sample_rate, bits }
    }

    /// As an owner's Mac lists them; the real list comes from the device.
    const HDB_630_USB: &[DeviceFormat] = &[
        at(44_100, 16),
        at(48_000, 16),
        at(48_000, 24),
        at(96_000, 24),
    ];
    const BTD_700: &[DeviceFormat] = &[
        at(44_100, 16),
        at(44_100, 24),
        at(48_000, 16),
        at(48_000, 24),
        at(96_000, 24),
    ];

    const LOSSY: Option<u8> = None;

    fn planned(
        formats: &[DeviceFormat],
        mode: OutputMode,
        source: (u32, Option<u8>),
        processing: bool,
    ) -> OutputPlan {
        plan(PlanRequest {
            source: SourceFormat {
                sample_rate: source.0,
                bits: source.1,
            },
            device_formats: formats,
            mode,
            processing,
        })
        .expect("a device with usable formats always gets a plan")
    }

    /// Checks the whole plan against the device format and fidelity expected.
    #[track_caller]
    fn check(
        formats: &[DeviceFormat],
        source: (u32, Option<u8>),
        processing: bool,
        device: DeviceFormat,
        fidelity: Fidelity,
    ) {
        let got = planned(formats, OutputMode::MatchSource, source, processing);
        let rates = (source.0, device.sample_rate);
        let expected = OutputPlan {
            device,
            resample: (fidelity == Fidelity::Resampled).then_some(rates),
            dither_bits: (fidelity != Fidelity::BitExact).then_some(device.bits.min(24)),
            fidelity,
        };
        assert_eq!(got, expected, "{source:?}, processing {processing}");
    }

    #[test]
    fn hdb_630_over_usb() {
        use Fidelity::*;
        for (source, device, fidelity) in [
            ((44_100, Some(16)), at(44_100, 16), BitExact),
            ((44_100, Some(24)), at(96_000, 24), Resampled),
            ((48_000, Some(16)), at(48_000, 16), BitExact),
            ((48_000, Some(24)), at(48_000, 24), BitExact),
            ((88_200, Some(24)), at(96_000, 24), Resampled),
            // 96 kHz is offered at 24 bits only; a 16-bit file fits in it.
            ((96_000, Some(16)), at(96_000, 24), BitExact),
            ((96_000, Some(24)), at(96_000, 24), BitExact),
            ((176_400, Some(24)), at(96_000, 24), Resampled),
            ((192_000, Some(24)), at(96_000, 24), Resampled),
            ((44_100, LOSSY), at(96_000, 24), Resampled),
            ((48_000, LOSSY), at(48_000, 24), SameRate),
        ] {
            check(HDB_630_USB, source, false, device, fidelity);
        }
        for (source, device, fidelity) in [
            ((44_100, Some(16)), at(96_000, 24), Resampled),
            ((44_100, Some(24)), at(96_000, 24), Resampled),
            ((48_000, Some(16)), at(48_000, 24), SameRate),
            ((48_000, Some(24)), at(48_000, 24), SameRate),
            ((88_200, Some(24)), at(96_000, 24), Resampled),
            ((96_000, Some(24)), at(96_000, 24), SameRate),
            ((176_400, Some(24)), at(96_000, 24), Resampled),
            ((192_000, Some(24)), at(96_000, 24), Resampled),
            ((44_100, LOSSY), at(96_000, 24), Resampled),
            ((48_000, LOSSY), at(48_000, 24), SameRate),
        ] {
            check(HDB_630_USB, source, true, device, fidelity);
        }
    }

    #[test]
    fn btd_700() {
        use Fidelity::*;
        for (source, device, unprocessed, processed) in [
            ((44_100, Some(24)), at(44_100, 24), BitExact, SameRate),
            ((48_000, Some(24)), at(48_000, 24), BitExact, SameRate),
            ((88_200, Some(24)), at(96_000, 24), Resampled, Resampled),
            ((96_000, Some(24)), at(96_000, 24), BitExact, SameRate),
            // A quarter of the rate is in the family, but would halve what's kept.
            ((176_400, Some(24)), at(96_000, 24), Resampled, Resampled),
            ((192_000, Some(24)), at(96_000, 24), Resampled, Resampled),
            ((44_100, LOSSY), at(44_100, 24), SameRate, SameRate),
            ((48_000, LOSSY), at(48_000, 24), SameRate, SameRate),
        ] {
            check(BTD_700, source, false, device, unprocessed);
            check(BTD_700, source, true, device, processed);
        }
        let cd = (44_100, Some(16));
        check(BTD_700, cd, false, at(44_100, 16), BitExact);
        check(BTD_700, cd, true, at(44_100, 24), SameRate);
    }

    #[test]
    fn resampling_prefers_the_nearest_rate_in_the_same_family() {
        use Fidelity::Resampled;
        let dac = &[
            at(44_100, 16),
            at(48_000, 24),
            at(88_200, 24),
            at(96_000, 24),
            at(176_400, 24),
            at(192_000, 24),
        ];
        check(dac, (44_100, Some(24)), false, at(88_200, 24), Resampled);
        check(dac, (352_800, Some(24)), false, at(176_400, 24), Resampled);
        check(dac, (384_000, Some(24)), false, at(192_000, 24), Resampled);

        let no_176 = &[at(48_000, 24), at(88_200, 24), at(96_000, 24)];
        check(
            no_176,
            (176_400, Some(24)),
            false,
            at(88_200, 24),
            Resampled,
        );
    }

    #[test]
    fn a_16_bit_device_still_plays_everything_with_dither() {
        use Fidelity::*;
        let old = &[at(44_100, 16), at(48_000, 16)];
        check(old, (44_100, Some(16)), false, at(44_100, 16), BitExact);
        check(old, (44_100, Some(24)), false, at(44_100, 16), SameRate);
        check(old, (44_100, Some(16)), true, at(44_100, 16), SameRate);
        check(old, (48_000, LOSSY), false, at(48_000, 16), SameRate);
        check(old, (96_000, Some(24)), false, at(48_000, 16), Resampled);
        check(old, (88_200, Some(24)), true, at(44_100, 16), Resampled);
    }

    #[test]
    fn a_rate_offered_only_at_16_bits_never_wins_over_depth() {
        use Fidelity::Resampled;
        let mixed = &[at(48_000, 24), at(96_000, 16)];
        for source in [(44_100, Some(24)), (96_000, Some(24)), (96_000, LOSSY)] {
            check(mixed, source, false, at(48_000, 24), Resampled);
            check(mixed, source, true, at(48_000, 24), Resampled);
        }
    }

    #[test]
    fn depth_is_the_smallest_that_fits_until_something_changes_the_samples() {
        use Fidelity::*;
        let deep = &[at(44_100, 32), at(44_100, 16), at(44_100, 24)];
        check(deep, (44_100, Some(16)), false, at(44_100, 16), BitExact);
        check(deep, (44_100, Some(20)), false, at(44_100, 24), BitExact);
        check(deep, (44_100, Some(16)), true, at(44_100, 32), SameRate);
        check(deep, (44_100, LOSSY), false, at(44_100, 24), SameRate);
        let only_32 = &[at(44_100, 32)];
        check(only_32, (44_100, Some(24)), false, at(44_100, 32), BitExact);
    }

    #[test]
    fn samples_deeper_than_f32_carries_are_never_called_bit_exact() {
        let source = (44_100, Some(32));
        let deep = &[at(44_100, 24), at(44_100, 32)];
        check(deep, source, false, at(44_100, 32), Fidelity::SameRate);
        // 24 bits already lose nothing audible, so there is no reason to
        // change the rate as well.
        let shallow = &[at(44_100, 24), at(88_200, 24)];
        check(shallow, source, false, at(44_100, 24), Fidelity::SameRate);
    }

    #[test]
    fn fixed_never_changes_the_device_format() {
        for (rate, held) in [
            (96_000, at(96_000, 24)),
            (44_100, at(44_100, 16)),
            (48_000, at(48_000, 24)),
            (88_200, at(96_000, 24)),
            (192_000, at(96_000, 24)),
        ] {
            for source_rate in [44_100, 48_000, 88_200, 96_000, 192_000] {
                for bits in [Some(16), Some(24), LOSSY] {
                    for processing in [false, true] {
                        let mode = OutputMode::Fixed(rate);
                        let source = (source_rate, bits);
                        let got = planned(HDB_630_USB, mode, source, processing);
                        assert_eq!(got.device, held, "fixed {rate}, {source:?}");
                        let exact = source_rate == held.sample_rate
                            && bits.is_some_and(|b| b <= held.bits)
                            && !processing;
                        assert_eq!(got.fidelity == Fidelity::BitExact, exact);
                        assert_eq!(got.dither_bits.is_none(), exact);
                        assert_eq!(got.resample.is_some(), source_rate != held.sample_rate);
                    }
                }
            }
        }
    }

    #[test]
    fn a_device_without_usable_formats_is_an_error() {
        for formats in [&[][..], &[at(0, 24), at(8_000, 8)]] {
            for mode in [OutputMode::MatchSource, OutputMode::Fixed(96_000)] {
                let result = plan(PlanRequest {
                    source: SourceFormat {
                        sample_rate: 44_100,
                        bits: Some(16),
                    },
                    device_formats: formats,
                    mode,
                    processing: false,
                });
                assert_eq!(result, Err(PlanError::NoFormats));
            }
        }
    }
}
