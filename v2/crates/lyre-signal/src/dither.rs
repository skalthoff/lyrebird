//! Rounds to the device's depth with TPDF dither.

/// Seeded, so a test can expect exact output.
pub struct Dither {
    /// Steps between silence and full scale.
    steps: f64,
    state: u64,
}

impl Dither {
    /// Depths above 24 bits are treated as 24, the most an `f32` sample holds.
    pub fn new(bits: u8, seed: u64) -> Self {
        let bits = bits.clamp(2, 24);
        Self {
            steps: f64::from(1u32 << (bits - 1)),
            state: seed,
        }
    }

    /// Writes samples that are exact multiples of one step at the depth.
    /// Covers as many samples as the shorter slice holds.
    pub fn process(&mut self, input: &[f64], output: &mut [f32]) {
        for (sample, out) in input.iter().zip(output) {
            let steps = (sample * self.steps + self.noise()).round_ties_even();
            // The cast turns NaN into silence, so it never reaches the device.
            let step = steps.clamp(-self.steps, self.steps - 1.0) as i32;
            *out = (f64::from(step) / self.steps) as f32;
        }
    }

    /// The difference of two uniform values: triangular, one step to each
    /// side, which makes the error's mean and power independent of the signal.
    fn noise(&mut self) -> f64 {
        let bits = self.next();
        let (high, low) = ((bits >> 32) as u32, bits as u32);
        (f64::from(high) - f64::from(low)) / (1u64 << 32) as f64
    }

    /// SplitMix64, which is even for any seed, zero included.
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn dithered(bits: u8, seed: u64, input: &[f64]) -> Vec<f32> {
        let mut output = vec![f32::NAN; input.len()];
        Dither::new(bits, seed).process(input, &mut output);
        output
    }

    /// Error in steps at the depth.
    fn errors(bits: u8, seed: u64, input: &[f64]) -> Vec<f64> {
        let steps = f64::from(1u32 << (bits - 1));
        let output = dithered(bits, seed, input);
        input
            .iter()
            .zip(output)
            .map(|(x, y)| (f64::from(y) - x) * steps)
            .collect()
    }

    fn sine(len: usize, amplitude: f64, period: f64) -> Vec<f64> {
        (0..len)
            .map(|n| amplitude * (2.0 * PI * n as f64 / period).sin())
            .collect()
    }

    #[test]
    fn output_lands_on_steps_and_stays_near_the_input() {
        let input = sine(20_000, 0.99, 131.7);
        for bits in [16, 24] {
            let steps = f64::from(1u32 << (bits - 1));
            for (x, y) in input.iter().zip(dithered(bits, 1, &input)) {
                let step = f64::from(y) * steps;
                assert_eq!(step.fract(), 0.0);
                assert!((step - x * steps).abs() <= 1.5);
            }
        }
    }

    #[test]
    fn full_scale_and_beyond_stops_at_the_last_step() {
        for bits in [16, 24, 32] {
            let steps = (1u32 << (bits.min(24) - 1)) as f32;
            let output = dithered(bits, 3, &[7.0, -7.0, f64::INFINITY, f64::NAN]);
            assert_eq!(output, [1.0 - 1.0 / steps, -1.0, 1.0 - 1.0 / steps, 0.0]);
        }
    }

    #[test]
    fn a_seed_fixes_the_output_whatever_the_block_size() {
        let input = sine(1_000, 0.3, 50.3);
        let whole = dithered(16, 7, &input);
        assert_eq!(whole, dithered(16, 7, &input));
        assert_ne!(whole, dithered(16, 8, &input));

        let mut dither = Dither::new(16, 7);
        let mut pieces = vec![0.0; input.len()];
        for (from, to) in input.chunks(34).zip(pieces.chunks_mut(34)) {
            dither.process(from, to);
        }
        assert_eq!(whole, pieces);
    }

    /// Without dither, or with a rectangular one, the mean or the power of the
    /// error would follow the signal's place between two steps.
    #[test]
    fn the_error_does_not_depend_on_the_signal() {
        const COUNT: usize = 200_000;
        for offset in [0.0, 0.25, 0.5, 0.9] {
            let input = vec![(1_000.0 + offset) / 32_768.0; COUNT];
            let errors = errors(16, 11, &input);
            let mean = errors.iter().sum::<f64>() / COUNT as f64;
            let power = errors.iter().map(|e| e * e).sum::<f64>() / COUNT as f64;
            assert!(mean.abs() < 0.005, "mean {mean} at {offset}");
            assert!((power - 0.25).abs() < 0.005, "power {power} at {offset}");
        }
    }

    #[test]
    fn the_error_spectrum_is_white() {
        const SIZE: usize = 256;
        const BANDS: usize = 16;
        let input = sine(SIZE * 400, 0.1, 44.1);
        let errors = errors(16, 5, &input);
        let mut power = [0.0; BANDS];
        for block in errors.chunks_exact(SIZE) {
            for bin in 0..SIZE / 2 {
                let step = 2.0 * PI * (bin as f64 + 0.5) / SIZE as f64;
                let (mut re, mut im) = (0.0, 0.0);
                for (n, e) in block.iter().enumerate() {
                    let (sin, cos) = (step * n as f64).sin_cos();
                    re += e * cos;
                    im += e * sin;
                }
                power[bin * BANDS / (SIZE / 2)] += re * re + im * im;
            }
        }
        let mean = power.iter().sum::<f64>() / BANDS as f64;
        for (band, p) in power.iter().enumerate() {
            assert!((p / mean - 1.0).abs() < 0.1, "band {band}: {}", p / mean);
        }
    }

    #[test]
    fn left_and_right_get_unrelated_noise() {
        let errors = errors(16, 9, &vec![0.0; 200_000]);
        let frames = errors.chunks_exact(2);
        let correlation = frames.map(|f| f[0] * f[1]).sum::<f64>() / 100_000.0;
        assert!(correlation.abs() < 0.005, "{correlation}");
    }

    #[test]
    fn a_tone_below_one_step_survives() {
        const PERIOD: f64 = 100.0;
        let input = sine(200_000, 0.3 / 32_768.0, PERIOD);
        let output = dithered(16, 2, &input);
        let found = output
            .iter()
            .enumerate()
            .map(|(n, y)| f64::from(*y) * (2.0 * PI * n as f64 / PERIOD).sin())
            .sum::<f64>()
            * 2.0
            / output.len() as f64;
        assert!((found * 32_768.0 - 0.3).abs() < 0.01, "{found}");
    }
}
