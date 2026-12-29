//! Sample-rate conversion as a pure function of the source.
//!
//! Every output frame is a weighted sum of the source frames around it and
//! nothing else. That lets the engine work out any stretch of the timeline a
//! second time and get the same samples, which a converter with inner state
//! can't do.

use std::f64::consts::PI;

/// The range kept flat and the start of full suppression, as parts of the
/// lower rate's highest frequency. At 44.1 kHz the first is 20 kHz.
const PASS: f64 = 0.91;
const STOP: f64 = 1.0;
const SUPPRESSION_DB: f64 = 130.0;

/// Rates that share few factors would need a row of weights for every one of
/// thousands of positions. Past this many, weights come from the two nearest.
const MAX_ROWS: u64 = 4096;

pub(crate) struct Kernel {
    pub from: u32,
    pub to: u32,
    up: u64,
    down: u64,
    /// Source frames used on each side. Even.
    wing: usize,
    rows: u64,
    weights: Vec<f64>,
}

impl Kernel {
    pub fn new(from: u32, to: u32) -> Self {
        let common = gcd(from, to);
        let up = u64::from(to / common);
        let lower = (f64::from(to) / f64::from(from)).min(1.0);
        let cutoff = lower * (PASS + STOP) / 2.0;
        let transition = lower * (STOP - PASS) * PI;
        let taps = (SUPPRESSION_DB - 7.95) / (2.285 * transition);
        let wing = ((taps / 2.0).ceil() as usize).next_multiple_of(2);
        let beta = 0.1102 * (SUPPRESSION_DB - 8.7);

        let rows = up.min(MAX_ROWS);
        let mut weights = Vec::with_capacity((rows as usize + 1) * 2 * wing);
        for row in 0..=rows {
            let between = row as f64 / rows as f64;
            let first = weights.len();
            weights.extend((0..2 * wing).map(|tap| {
                let distance = tap as f64 - (wing - 1) as f64 - between;
                sinc(cutoff * distance) * kaiser(distance / wing as f64, beta)
            }));
            // Every position passes a constant unchanged.
            let sum: f64 = weights[first..].iter().sum();
            weights[first..].iter_mut().for_each(|w| *w /= sum);
        }
        Self {
            from,
            to,
            up,
            down: u64::from(from / common),
            wing,
            rows,
            weights,
        }
    }

    pub fn wing(&self) -> usize {
        self.wing
    }

    /// Where output frame `n` falls: the source frame at or before it, and how
    /// far past that in units of 1/`up`.
    pub fn locate(&self, n: u64) -> (u64, u64) {
        let at = n * self.down;
        (at / self.up, at % self.up)
    }

    /// The first output frame at or after source frame `n`.
    pub fn first_at(&self, n: u64) -> u64 {
        (n * self.up).div_ceil(self.down)
    }

    /// One output frame. `window` holds `2 * wing` source frames, the one from
    /// `locate` being number `wing - 1`.
    pub fn frame(&self, window: &[f64], past: u64) -> [f64; 2] {
        if self.rows == self.up {
            return self.weigh(window, past);
        }
        let row = past as f64 / self.up as f64 * self.rows as f64;
        let share = row.fract();
        let low = self.weigh(window, row as u64);
        let high = self.weigh(window, row as u64 + 1);
        [0, 1].map(|side| low[side] * (1.0 - share) + high[side] * share)
    }

    fn weigh(&self, window: &[f64], row: u64) -> [f64; 2] {
        let taps = 2 * self.wing;
        let weights = &self.weights[row as usize * taps..][..taps];
        // Four sums side by side let the compiler use vector registers.
        let mut sums = [[0.0; 2]; 4];
        for (frames, weights) in window.chunks_exact(8).zip(weights.chunks_exact(4)) {
            for ((sum, frame), weight) in sums.iter_mut().zip(frames.chunks_exact(2)).zip(weights) {
                sum[0] += frame[0] * weight;
                sum[1] += frame[1] * weight;
            }
        }
        sums.iter()
            .fold([0.0; 2], |a, b| [a[0] + b[0], a[1] + b[1]])
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

fn kaiser(x: f64, beta: f64) -> f64 {
    bessel(beta * (1.0 - x * x).max(0.0).sqrt()) / bessel(beta)
}

/// The modified Bessel function of order 0.
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-17 {
        term *= (x / (2.0 * k)).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Converts a sine and returns the output with the frames near the ends,
    /// where the source is missing, left out.
    fn converted(from: u32, to: u32, hz: f64) -> Vec<f64> {
        let kernel = Kernel::new(from, to);
        let wing = kernel.wing();
        let source: Vec<f64> = (0..8 * wing)
            .flat_map(|n| {
                let s = (2.0 * PI * hz * n as f64 / f64::from(from)).sin();
                [s, -s]
            })
            .collect();
        let range = kernel.first_at(wing as u64)..kernel.first_at(7 * wing as u64 - 1);
        range
            .map(|n| {
                let (at, past) = kernel.locate(n);
                let window = &source[2 * (at as usize + 1 - wing)..][..4 * wing];
                let [left, right] = kernel.frame(window, past);
                assert_eq!(left, -right);
                left
            })
            .collect()
    }

    fn error(from: u32, to: u32, hz: f64, expected: f64) -> f64 {
        let first = {
            let kernel = Kernel::new(from, to);
            kernel.first_at(kernel.wing() as u64)
        };
        let samples = converted(from, to, hz);
        let ideal = |i: usize| (2.0 * PI * hz * (first + i as u64) as f64 / f64::from(to)).sin();
        samples
            .iter()
            .enumerate()
            .map(|(i, s)| (s - expected * ideal(i)).abs())
            .fold(0.0, f64::max)
    }

    #[test]
    fn audible_tones_pass_unchanged() {
        // 44,101 Hz has no useful factor in common with 96 kHz.
        for (from, to) in [
            (44_100, 96_000),
            (88_200, 96_000),
            (192_000, 96_000),
            (176_400, 44_100),
            (48_000, 44_100),
            (44_101, 96_000),
        ] {
            for hz in [40.0, 997.0, 12_345.0, 20_000.0] {
                let error = error(from, to, hz, 1.0);
                assert!(error < 2e-6, "{from} to {to} at {hz} Hz is off by {error}");
            }
        }
    }

    #[test]
    fn what_the_lower_rate_cannot_hold_is_removed() {
        for (from, to, hz) in [
            (96_000, 44_100, 22_100.0),
            (96_000, 44_100, 30_000.0),
            (192_000, 48_000, 70_000.0),
        ] {
            let error = error(from, to, hz, 0.0);
            assert!(error < 2e-6, "{hz} Hz leaves {error}");
        }
    }

    #[test]
    fn frames_line_up_at_both_rates() {
        let kernel = Kernel::new(44_100, 96_000);
        assert_eq!(kernel.first_at(44_100), 96_000);
        assert_eq!(kernel.locate(96_000), (44_100, 0));
        // The first output frame at or after a source frame, and not one more.
        for source in 1..500 {
            let first = kernel.first_at(source);
            let (at, past) = kernel.locate(first);
            assert!(at >= source, "{source}");
            let (before, _) = kernel.locate(first - 1);
            assert!(before < source, "{source}");
            assert!(at > source || past < 147);
        }
    }
}
