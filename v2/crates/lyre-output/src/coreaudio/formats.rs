//! Turns a stream's list of physical formats into the short list the planner
//! works with, and back into the one format to set.

use lyre_signal::DeviceFormat;

// From CoreAudioBaseTypes.h.
const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
const IS_FLOAT: u32 = 1 << 0;
const IS_NON_MIXABLE: u32 = 1 << 6;

/// The rates a device that takes any rate in a range is offered at.
const USUAL_RATES: [u32; 14] = [
    8_000, 11_025, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400,
    192_000, 352_800, 384_000,
];

/// Core Audio's `AudioStreamBasicDescription`, field for field.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StreamFormat {
    pub sample_rate: f64,
    pub id: u32,
    pub flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels: u32,
    pub bits: u32,
}

/// One entry of a stream's list of formats.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RangedFormat {
    pub format: StreamFormat,
    pub min_rate: f64,
    pub max_rate: f64,
}

/// Rates come back as floating point, so an exact comparison would be a guess
/// about each driver's arithmetic.
pub(crate) fn same_rate(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.5
}

impl StreamFormat {
    /// True when the hardware does the same thing in both formats. The device
    /// may report other packing than it was asked for.
    pub fn matches(&self, other: &Self) -> bool {
        same_rate(self.sample_rate, other.sample_rate)
            && self.id == other.id
            && self.bits == other.bits
            && self.channels == other.channels
            && self.is_float() == other.is_float()
    }

    /// True for interleaved or separate 32-bit float samples in the machine's
    /// own byte order, the only kind the callback writes.
    pub fn is_native_float(&self) -> bool {
        const IS_BIG_ENDIAN: u32 = 1 << 1;
        self.id == LINEAR_PCM
            && self.is_float()
            && self.flags & IS_BIG_ENDIAN == 0
            && self.bits == 32
    }

    fn is_float(&self) -> bool {
        self.flags & IS_FLOAT != 0
    }

    /// A non-mixable format makes the system take the device away from every
    /// other app, and hands the callback integers.
    fn is_usable(&self) -> bool {
        self.id == LINEAR_PCM && self.flags & IS_NON_MIXABLE == 0 && self.channels >= 2
    }
}

impl RangedFormat {
    fn rates(&self) -> Vec<u32> {
        if same_rate(self.min_rate, self.max_rate) {
            let rate = self.max_rate.max(self.format.sample_rate).round();
            return if rate >= 1.0 {
                vec![rate as u32]
            } else {
                Vec::new()
            };
        }
        USUAL_RATES
            .into_iter()
            .filter(|&rate| (self.min_rate..=self.max_rate).contains(&f64::from(rate)))
            .collect()
    }
}

/// Every rate and depth the stream can play stereo at, lowest first.
pub(crate) fn stereo_formats(available: &[RangedFormat]) -> Vec<DeviceFormat> {
    let mut formats: Vec<DeviceFormat> = available
        .iter()
        .filter(|entry| entry.format.is_usable())
        .filter_map(|entry| Some((entry, u8::try_from(entry.format.bits).ok()?)))
        .flat_map(|(entry, bits)| {
            entry
                .rates()
                .into_iter()
                .map(move |sample_rate| DeviceFormat { sample_rate, bits })
        })
        .collect();
    formats.sort_unstable_by_key(|format| (format.sample_rate, format.bits));
    formats.dedup();
    formats
}

/// The physical format to set for `wanted`. Of several that fit, the one with
/// the fewest channels wins, then integers over float.
pub(crate) fn pick(available: &[RangedFormat], wanted: DeviceFormat) -> Option<StreamFormat> {
    available
        .iter()
        .filter(|entry| {
            entry.format.is_usable()
                && entry.format.bits == u32::from(wanted.bits)
                && entry.rates().contains(&wanted.sample_rate)
        })
        .min_by_key(|entry| (entry.format.channels, entry.format.is_float()))
        .map(|entry| StreamFormat {
            sample_rate: f64::from(wanted.sample_rate),
            ..entry.format
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use lyre_engine::sim;

    use super::*;

    const SIGNED_INTEGER: u32 = 1 << 2;
    const PACKED: u32 = 1 << 3;

    pub(crate) fn pcm(sample_rate: u32, bits: u32, channels: u32) -> StreamFormat {
        let bytes_per_frame = bits / 8 * channels;
        StreamFormat {
            sample_rate: f64::from(sample_rate),
            id: LINEAR_PCM,
            flags: SIGNED_INTEGER | PACKED,
            bytes_per_packet: bytes_per_frame,
            frames_per_packet: 1,
            bytes_per_frame,
            channels,
            bits,
        }
    }

    pub(crate) fn fixed(format: StreamFormat) -> RangedFormat {
        RangedFormat {
            format,
            min_rate: format.sample_rate,
            max_rate: format.sample_rate,
        }
    }

    fn list(formats: &[DeviceFormat]) -> Vec<RangedFormat> {
        formats
            .iter()
            .map(|format| fixed(pcm(format.sample_rate, format.bits.into(), 2)))
            .collect()
    }

    #[test]
    fn the_headphones_list_survives_as_it_is() {
        let mut available = list(sim::HDB_630_USB);
        available.reverse();
        assert_eq!(stereo_formats(&available), sim::HDB_630_USB);
        for &format in sim::HDB_630_USB {
            let picked = pick(&available, format).expect("a listed format can be set");
            assert_eq!(picked, pcm(format.sample_rate, format.bits.into(), 2));
        }
    }

    #[test]
    fn a_depth_missing_at_one_rate_is_not_replaced_by_another() {
        let available = list(sim::HDB_630_USB);
        for (sample_rate, bits) in [(44_100, 24), (96_000, 16), (88_200, 24)] {
            assert_eq!(pick(&available, DeviceFormat { sample_rate, bits }), None);
        }
    }

    #[test]
    fn a_range_becomes_the_usual_rates_inside_it() {
        let any_rate = RangedFormat {
            format: StreamFormat {
                sample_rate: 0.0,
                ..pcm(0, 24, 2)
            },
            min_rate: 44_100.0,
            max_rate: 96_000.0,
        };
        let rates: Vec<u32> = stereo_formats(&[any_rate])
            .iter()
            .map(|format| format.sample_rate)
            .collect();
        assert_eq!(rates, [44_100, 48_000, 88_200, 96_000]);

        let wanted = DeviceFormat {
            sample_rate: 88_200,
            bits: 24,
        };
        let picked = pick(&[any_rate], wanted).expect("inside the range");
        assert_eq!(picked.sample_rate, 88_200.0);
    }

    #[test]
    fn formats_that_cannot_carry_mixable_stereo_are_left_out() {
        let ac3 = StreamFormat {
            id: u32::from_be_bytes(*b"ac-3"),
            ..pcm(48_000, 16, 2)
        };
        let exclusive_only = StreamFormat {
            flags: SIGNED_INTEGER | PACKED | IS_NON_MIXABLE,
            ..pcm(48_000, 24, 2)
        };
        let available = [
            fixed(ac3),
            fixed(exclusive_only),
            fixed(pcm(16_000, 16, 1)),
            fixed(pcm(48_000, 32, 2)),
        ];
        assert_eq!(
            stereo_formats(&available),
            [DeviceFormat {
                sample_rate: 48_000,
                bits: 32
            }]
        );
        let taken = DeviceFormat {
            sample_rate: 48_000,
            bits: 24,
        };
        assert_eq!(pick(&available, taken), None);
    }

    #[test]
    fn the_callback_only_writes_native_floats() {
        const IS_BIG_ENDIAN: u32 = 1 << 1;
        const IS_NON_INTERLEAVED: u32 = 1 << 5;
        let with = |flags, bits| StreamFormat {
            flags,
            ..pcm(48_000, bits, 2)
        };
        assert!(with(IS_FLOAT | PACKED, 32).is_native_float());
        assert!(with(IS_FLOAT | PACKED | IS_NON_INTERLEAVED, 32).is_native_float());
        assert!(!with(IS_FLOAT | PACKED | IS_BIG_ENDIAN, 32).is_native_float());
        assert!(!with(IS_FLOAT | PACKED, 64).is_native_float());
        assert!(!with(SIGNED_INTEGER | PACKED, 32).is_native_float());
    }

    #[test]
    fn prefers_plain_stereo_integers() {
        let float = StreamFormat {
            flags: IS_FLOAT | PACKED,
            ..pcm(48_000, 32, 2)
        };
        let available = [
            fixed(pcm(48_000, 32, 8)),
            fixed(float),
            fixed(pcm(48_000, 32, 2)),
        ];
        let wanted = DeviceFormat {
            sample_rate: 48_000,
            bits: 32,
        };
        assert_eq!(pick(&available, wanted), Some(pcm(48_000, 32, 2)));
    }
}
