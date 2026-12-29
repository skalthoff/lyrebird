//! Parametric EQ on the host, for curves the headphones' own five bands
//! can't hold.

use std::f64::consts::{LN_10, PI};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BandKind {
    Peak,
    LowShelf,
    HighShelf,
}

/// A band whose numbers make no filter (not finite, a gain of 1,000 dB or
/// more, or a frequency or Q at or below zero) is left out rather than allowed
/// to ruin the sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub kind: BandKind,
    pub hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

impl Band {
    fn changes_samples(&self) -> bool {
        let usable = |v: f64| v.is_finite() && v > 0.0;
        let gain = self.gain_db.abs();
        gain > 0.0 && gain < 1_000.0 && usable(self.hz) && usable(self.q)
    }

    /// Radians per sample. Held just below Nyquist, where a peak or a high
    /// shelf fades out and a low shelf covers the whole band.
    fn angle(&self, sample_rate: f64) -> f64 {
        2.0 * PI * self.hz.min(0.499 * sample_rate) / sample_rate
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EqCurve {
    pub preamp_db: f64,
    pub bands: Vec<Band>,
}

impl EqCurve {
    /// True when the curve changes nothing, so the engine can skip it.
    pub fn is_flat(&self) -> bool {
        self.preamp() == 0.0 && self.active().next().is_none()
    }

    /// The preamp that keeps the curve's loudest point at or below 0 dB.
    /// Zero for a curve that never boosts by 0.001 dB or more. The curve's own
    /// preamp is ignored.
    pub fn safe_preamp_db(&self, sample_rate: u32) -> f64 {
        let rate = f64::from(sample_rate);
        let filters = self.filters(sample_rate);
        let at = |phi: f64| filters.iter().map(|f| f.response_db(phi)).sum::<f64>();
        // Over u = ln(tan(w/2)) every band has the shape of its analogue
        // original, however close to Nyquist it is.
        let over_u = |u: f64| {
            let squared = (2.0 * u).exp();
            at(squared / (1.0 + squared))
        };

        let mut grid = Vec::new();
        for band in self.active() {
            let centre = (band.angle(rate) / 2.0).tan().ln();
            let amplitude = band.gain_db.abs() / 40.0 * LN_10;
            // A sharp shelf rings above and below its centre, not at it.
            let offset = match band.kind {
                BandKind::Peak => 0.0,
                BandKind::LowShelf | BandKind::HighShelf => amplitude / 2.0,
            };
            // Wide steps for where skirts add up, fine ones for a sharp top.
            let sharpness = band.q * amplitude.exp();
            for middle in [centre - offset, centre, centre + offset] {
                for step in [0.1, 0.1 / sharpness] {
                    grid.extend((-64..=64).map(|k| middle + f64::from(k) * step));
                }
            }
        }
        grid.sort_by(f64::total_cmp);

        let values: Vec<f64> = grid.iter().map(|&u| over_u(u)).collect();
        let ends = at(0.0).max(at(1.0));
        let highest = values.iter().copied().fold(ends, f64::max);
        // The steps are fine enough that no top is missed by a whole dB, so
        // lower hills need no search.
        let loudest = grid
            .windows(3)
            .zip(values.windows(3))
            .filter(|(_, v)| v[1] >= v[0] && v[1] >= v[2] && v[1] > highest - 1.0)
            .map(|(u, _)| maximum(over_u, u[0], u[2]))
            .fold(highest, f64::max);

        // Rounding alone can lift a curve that only cuts a little above 0 dB.
        if loudest < 1e-3 {
            return 0.0;
        }
        // A hair below, so the search's last digit can't leave it above 0 dB.
        -loudest - 1e-9
    }

    /// Response at `hz`, preamp included.
    pub fn response_db(&self, hz: f64, sample_rate: u32) -> f64 {
        let phi = (PI * hz / f64::from(sample_rate)).sin().powi(2);
        let bands = self.filters(sample_rate);
        self.preamp() + bands.iter().map(|f| f.response_db(phi)).sum::<f64>()
    }

    fn preamp(&self) -> f64 {
        if self.preamp_db.is_finite() {
            self.preamp_db
        } else {
            0.0
        }
    }

    fn active(&self) -> impl Iterator<Item = &Band> {
        self.bands.iter().filter(|band| band.changes_samples())
    }

    fn filters(&self, sample_rate: u32) -> Vec<Biquad> {
        self.active()
            .map(|band| Biquad::new(band, f64::from(sample_rate)))
            .collect()
    }
}

/// Golden-section search for the top of a single hill between `low` and `high`.
fn maximum(f: impl Fn(f64) -> f64, mut low: f64, mut high: f64) -> f64 {
    let ratio = (5f64.sqrt() - 1.0) / 2.0;
    let mut best = f64::NEG_INFINITY;
    for _ in 0..24 {
        let span = (high - low) * ratio;
        let (left, right) = (high - span, low + span);
        let (at_left, at_right) = (f(left), f(right));
        best = best.max(at_left).max(at_right);
        if at_left > at_right {
            high = right;
        } else {
            low = left;
        }
    }
    best
}

/// Normalised so that a0 is 1.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a1: f64,
    a2: f64,
}

impl Biquad {
    /// The Audio EQ Cookbook by Robert Bristow-Johnson.
    fn new(band: &Band, sample_rate: f64) -> Self {
        let (sin, cos) = band.angle(sample_rate).sin_cos();
        let alpha = sin / (2.0 * band.q);
        let a = 10f64.powf(band.gain_db / 40.0);
        let (up, down) = (a + 1.0, a - 1.0);
        let slope = 2.0 * a.sqrt() * alpha;
        let (b, a) = match band.kind {
            BandKind::Peak => (
                [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
                [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
            ),
            BandKind::LowShelf => (
                [
                    a * (up - down * cos + slope),
                    2.0 * a * (down - up * cos),
                    a * (up - down * cos - slope),
                ],
                [
                    up + down * cos + slope,
                    -2.0 * (down + up * cos),
                    up + down * cos - slope,
                ],
            ),
            BandKind::HighShelf => (
                [
                    a * (up + down * cos + slope),
                    -2.0 * a * (down + up * cos),
                    a * (up + down * cos - slope),
                ],
                [
                    up - down * cos + slope,
                    2.0 * (down - up * cos),
                    up - down * cos - slope,
                ],
            ),
        };
        Self {
            b: b.map(|c| c / a[0]),
            a1: a[1] / a[0],
            a2: a[2] / a[0],
        }
    }

    /// `phi` is sin²(w/2). Written this way it stays accurate at low
    /// frequencies, where the cosine form cancels.
    fn response_db(&self, phi: f64) -> f64 {
        let power = |[c0, c1, c2]: [f64; 3]| {
            let sum = c0 + c1 + c2;
            let cross = c0 * c1 + 4.0 * c0 * c2 + c1 * c2;
            sum * sum - 4.0 * cross * phi + 16.0 * c0 * c2 * phi * phi
        };
        10.0 * (power(self.b) / power([1.0, self.a1, self.a2])).log10()
    }
}

struct Section {
    filter: Biquad,
    state: [[f64; 2]; 2],
}

impl Section {
    /// Transposed direct form II.
    fn run(&mut self, frames: &mut [[f64; 2]]) {
        let Biquad { b, a1, a2 } = self.filter;
        let [mut s1, mut s2] = self.state;
        for frame in frames {
            for (channel, sample) in frame.iter_mut().enumerate() {
                let x = *sample;
                let y = b[0] * x + s1[channel];
                s1[channel] = b[1] * x - a1 * y + s2[channel];
                s2[channel] = b[2] * x - a2 * y;
                *sample = y;
            }
        }
        // A float file can hold NaN or infinity, which would otherwise stay
        // in the filter and silence everything after it.
        let finite = s1.iter().chain(&s2).all(|s| s.is_finite());
        self.state = if finite { [s1, s2] } else { Default::default() };
    }
}

/// Stereo, interleaved. Keeps its state across `process` calls, so a gapless
/// join runs through it as one stream.
pub struct Equalizer {
    preamp: f64,
    sections: Vec<Section>,
}

impl Equalizer {
    pub fn new(curve: &EqCurve, sample_rate: u32) -> Self {
        let section = |filter| Section {
            filter,
            state: Default::default(),
        };
        Self {
            preamp: 10f64.powf(curve.preamp() / 20.0),
            sections: curve
                .filters(sample_rate)
                .into_iter()
                .map(section)
                .collect(),
        }
    }

    pub fn process(&mut self, interleaved: &mut [f64]) {
        let (frames, _) = interleaved.as_chunks_mut::<2>();
        if self.preamp != 1.0 {
            for sample in frames.as_flattened_mut() {
                *sample *= self.preamp;
            }
        }
        for section in &mut self.sections {
            section.run(frames);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn band(kind: BandKind, hz: f64, gain_db: f64, q: f64) -> Band {
        Band {
            kind,
            hz,
            gain_db,
            q,
        }
    }

    fn curve(preamp_db: f64, bands: &[Band]) -> EqCurve {
        EqCurve {
            preamp_db,
            bands: bands.to_vec(),
        }
    }

    /// Every kind, overlapping bands, and extremes at both ends.
    fn busy() -> EqCurve {
        curve(
            -4.5,
            &[
                band(BandKind::LowShelf, 70.0, 5.0, 0.71),
                band(BandKind::Peak, 27.0, -2.3, 0.6),
                band(BandKind::Peak, 980.0, -1.5, 5.0),
                band(BandKind::Peak, 2_400.0, 6.5, 2.0),
                band(BandKind::Peak, 3_100.0, 4.0, 8.0),
                band(BandKind::Peak, 19_000.0, 12.0, 2.0),
                band(BandKind::HighShelf, 11_600.0, -6.0, 0.71),
            ],
        )
    }

    /// Filters a sine and measures what comes out once it has settled. The
    /// right channel gets the same sine at half the level.
    fn measured_db(curve: &EqCurve, hz: f64, sample_rate: u32) -> [f64; 2] {
        let step = 2.0 * PI * hz / f64::from(sample_rate);
        let settle = sample_rate as usize / 2;
        // Whole periods, near enough, so the projection doesn't leak.
        let periods = (hz * 0.25).ceil();
        let length = (periods * f64::from(sample_rate) / hz).round() as usize;
        let mut samples: Vec<f64> = (0..settle + length)
            .flat_map(|n| {
                let x = (step * n as f64).sin();
                [x, x / 2.0]
            })
            .collect();
        Equalizer::new(curve, sample_rate).process(&mut samples);
        [(0, 1.0), (1, 0.5)].map(|(channel, level)| {
            // Least squares for a·sin + b·cos.
            let (mut ss, mut cc, mut sc, mut xs, mut xc) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for n in settle..settle + length {
                let (sin, cos) = (step * n as f64).sin_cos();
                let x = samples[2 * n + channel];
                ss += sin * sin;
                cc += cos * cos;
                sc += sin * cos;
                xs += x * sin;
                xc += x * cos;
            }
            let det = ss * cc - sc * sc;
            let a = (xs * cc - xc * sc) / det;
            let b = (xc * ss - xs * sc) / det;
            20.0 * (a.hypot(b) / level).log10()
        })
    }

    #[test]
    fn the_drawn_response_is_what_the_filter_does() {
        let curve = busy();
        for sample_rate in [44_100, 96_000] {
            for hz in [
                20.0, 63.0, 150.0, 980.0, 2_400.0, 3_100.0, 9_000.0, 19_500.0,
            ] {
                let drawn = curve.response_db(hz, sample_rate);
                for measured in measured_db(&curve, hz, sample_rate) {
                    assert!(
                        (drawn - measured).abs() < 1e-3,
                        "{hz} Hz at {sample_rate}: drawn {drawn}, measured {measured}"
                    );
                }
            }
        }
    }

    #[test]
    fn each_kind_puts_its_gain_where_it_says() {
        let near = |got: f64, want: f64| assert!((got - want).abs() < 1e-6, "{got} is not {want}");
        let single = |kind| curve(0.0, &[band(kind, 1_000.0, 6.0, 0.7)]);
        let (bottom, top) = (0.0, 24_000.0);

        let peak = single(BandKind::Peak);
        near(peak.response_db(1_000.0, 48_000), 6.0);
        near(peak.response_db(bottom, 48_000), 0.0);
        near(peak.response_db(top, 48_000), 0.0);

        let low = single(BandKind::LowShelf);
        near(low.response_db(bottom, 48_000), 6.0);
        near(low.response_db(1_000.0, 48_000), 3.0);
        near(low.response_db(top, 48_000), 0.0);

        let high = single(BandKind::HighShelf);
        near(high.response_db(bottom, 48_000), 0.0);
        near(high.response_db(1_000.0, 48_000), 3.0);
        near(high.response_db(top, 48_000), 6.0);
    }

    /// The bilinear transform bends the frequency axis and nothing else, so
    /// each band has to match its analogue original on the bent axis.
    #[test]
    fn each_kind_has_the_shape_of_its_analogue_original() {
        const RATE: u32 = 48_000;
        let power = |real: f64, imaginary: f64| real * real + imaginary * imaginary;
        for (gain_db, q) in [(6.0, 0.71), (-9.0, 0.4), (4.0, 3.0)] {
            let a = 10f64.powf(gain_db / 40.0);
            for hz in [40.0, 700.0, 2_000.0, 5_000.0, 21_000.0] {
                let bent = |hz: f64| (PI * hz / f64::from(RATE)).tan();
                let w = bent(hz) / bent(2_000.0);
                let (low, high) = (a - w * w, 1.0 - a * w * w);
                let damping = w * a.sqrt() / q;
                for (kind, expected) in [
                    (
                        BandKind::Peak,
                        power(1.0 - w * w, w * a / q) / power(1.0 - w * w, w / a / q),
                    ),
                    (
                        BandKind::LowShelf,
                        a * a * power(low, damping) / power(high, damping),
                    ),
                    (
                        BandKind::HighShelf,
                        a * a * power(high, damping) / power(low, damping),
                    ),
                ] {
                    let drawn = curve(0.0, &[band(kind, 2_000.0, gain_db, q)]);
                    let got = drawn.response_db(hz, RATE);
                    let expected = 10.0 * expected.log10();
                    assert!((got - expected).abs() < 1e-6, "{kind:?} at {hz} Hz");
                }
            }
        }
    }

    #[test]
    fn the_safe_preamp_just_fits() {
        let narrow_on_a_shelf = curve(
            3.0,
            &[
                band(BandKind::LowShelf, 200.0, 4.0, 0.5),
                band(BandKind::Peak, 61.7, 9.0, 20.0),
                band(BandKind::Peak, 64.9, 9.0, 20.0),
            ],
        );
        let high_shelf = curve(0.0, &[band(BandKind::HighShelf, 9_000.0, 5.0, 0.71)]);
        // Sharp shelves are loudest beside their centres.
        let far_beside = curve(
            0.0,
            &[
                band(BandKind::LowShelf, 1_098.0, -10.0, 11.0),
                band(BandKind::LowShelf, 920.0, 9.0, 26.0),
            ],
        );
        let close_beside = curve(
            0.0,
            &[
                band(BandKind::LowShelf, 941.0, -10.0, 25.0),
                band(BandKind::HighShelf, 917.0, 9.0, 32.0),
            ],
        );
        for mut curve in [
            busy(),
            narrow_on_a_shelf,
            high_shelf,
            far_beside,
            close_beside,
        ] {
            curve.preamp_db = curve.safe_preamp_db(44_100);
            // From 1 Hz to Nyquist, fine enough for the narrowest band.
            let octaves = 22_050f64.log2();
            let loudest = (0..=60_000)
                .map(|k| 2f64.powf(octaves * f64::from(k) / 60_000.0))
                .map(|hz| curve.response_db(hz, 44_100))
                .fold(f64::NEG_INFINITY, f64::max);
            assert!((-1e-3..=0.0).contains(&loudest), "{loudest}");
        }
    }

    #[test]
    fn a_curve_that_only_cuts_needs_no_preamp() {
        assert_eq!(EqCurve::default().safe_preamp_db(48_000), 0.0);
        for kind in [BandKind::Peak, BandKind::LowShelf, BandKind::HighShelf] {
            for hz in [20.0, 70.0, 1_000.0, 8_000.0, 20_000.0] {
                let cuts = curve(
                    -3.0,
                    &[band(kind, hz, -6.0, 0.7), band(kind, 60.0, -2.0, 0.5)],
                );
                assert_eq!(cuts.safe_preamp_db(48_000), 0.0, "{kind:?} at {hz} Hz");
            }
        }
    }

    #[test]
    fn a_curve_without_effect_leaves_every_bit_alone() {
        let nothing = curve(
            0.0,
            &[
                band(BandKind::Peak, 1_000.0, 0.0, 1.0),
                band(BandKind::Peak, 1_000.0, 6.0, 0.0),
                band(BandKind::LowShelf, -5.0, 6.0, 1.0),
                band(BandKind::HighShelf, f64::NAN, 6.0, 1.0),
                band(BandKind::LowShelf, 1_000.0, 10_000.0, 1.0),
            ],
        );
        assert!(nothing.is_flat());
        let input: Vec<f64> = (0..1_000).map(|n| (f64::from(n) * 0.37).sin()).collect();
        let mut output = input.clone();
        Equalizer::new(&nothing, 48_000).process(&mut output);
        assert_eq!(input, output);

        assert!(!curve(-1.0, &[]).is_flat());
        assert!(!curve(0.0, &[band(BandKind::Peak, 1_000.0, 0.1, 1.0)]).is_flat());
    }

    #[test]
    fn a_band_beyond_nyquist_stays_stable() {
        for kind in [BandKind::Peak, BandKind::LowShelf, BandKind::HighShelf] {
            let curve = curve(0.0, &[band(kind, 30_000.0, 6.0, 1.0)]);
            let mut samples = vec![0.0; 200_000];
            samples[0] = 1.0;
            Equalizer::new(&curve, 44_100).process(&mut samples);
            // An unstable filter ends in NaN, which passes for silence in a
            // maximum but not here.
            let quiet = samples[100_000..].iter().all(|s| s.abs() < 1e-9);
            assert!(quiet, "{kind:?} still rings");
            let expected = if kind == BandKind::LowShelf { 6.0 } else { 0.0 };
            assert!((curve.response_db(1_000.0, 44_100) - expected).abs() < 0.01);
        }
    }

    #[test]
    fn block_size_makes_no_difference() {
        let input: Vec<f64> = (0..4_000).map(|n| (f64::from(n) * 0.61).sin()).collect();
        let mut whole = input.clone();
        Equalizer::new(&busy(), 48_000).process(&mut whole);

        let mut pieces = input;
        let mut eq = Equalizer::new(&busy(), 48_000);
        let mut rest = pieces.as_mut_slice();
        for frames in [1, 7, 512, 3].into_iter().cycle() {
            let (block, after) = rest.split_at_mut((2 * frames).min(rest.len()));
            eq.process(block);
            rest = after;
            if rest.is_empty() {
                break;
            }
        }
        assert_eq!(whole, pieces);
    }

    #[test]
    fn a_bad_sample_does_not_outlive_its_block() {
        let mut eq = Equalizer::new(&busy(), 48_000);
        eq.process(&mut [f64::NAN, 0.5, 0.25, f64::INFINITY]);
        let mut next = [0.5; 64];
        eq.process(&mut next);
        assert!(next.iter().all(|s| s.is_finite()));
    }
}
