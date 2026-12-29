//! Loudness and the limiter that makes a boost safe.

use std::collections::VecDeque;
use std::f64::consts::PI;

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

/// Wide enough for any real recording. More than this is a broken tag.
const GAIN_RANGE_DB: (f32, f32) = (-24.0, 12.0);

/// dB to apply for `mode`: album gain falls back to track gain, and the
/// result is held to a sane range. Without a usable value it is 0.
pub fn gain_db(mode: Loudness, track_db: Option<f32>, album_db: Option<f32>) -> f32 {
    let usable = |db: Option<f32>| db.filter(|db| db.is_finite());
    let wanted = match mode {
        Loudness::Off => None,
        Loudness::Track => usable(track_db),
        Loudness::Album => usable(album_db).or(usable(track_db)),
    };
    let (lowest, highest) = GAIN_RANGE_DB;
    wanted.map_or(0.0, |db| db.clamp(lowest, highest))
}

/// A look-ahead limiter with a true-peak ceiling. Transparent, sample for
/// sample apart from its fixed delay, while the signal stays below it.
///
/// Both channels always get the same gain, so the stereo image holds still.
/// The first `latency_frames` it puts out are silence, and the last frames of
/// a stream come out only after that much silence is fed in.
pub struct Limiter {
    ceiling: f64,
    release: f64,
    gain: f64,
    detector: TruePeak,
    lowest: SlidingMinimum,
    /// Two averages in a row turn a step in gain into a smooth S.
    ramps: [Ramp; 2],
    /// The number of fixed-point units both ramps report for a gain of 0.
    full_cut: f64,
    delay: Vec<[f64; 2]>,
    position: usize,
}

const RELEASE_DB_PER_SECOND: f64 = 20.0;

/// The release starts from here even after a cut to nothing.
const RELEASE_FLOOR: f64 = 1e-3;

/// Cuts are summed as integers in these units, because a running sum of
/// floats would never quite return to zero, and so never be transparent again.
const CUT_UNITS: f64 = (1u64 << 32) as f64;

impl Limiter {
    pub fn new(sample_rate: u32, ceiling_db: f64) -> Self {
        // 2.5 ms each, so the gain takes 5 ms to come down.
        let ramp = (sample_rate as usize / 400).max(1);
        let both_ramps = 2 * ramp - 1;
        // The lowest gain has to cover every sample that shapes a peak, and
        // the ramps have to be done by the first of them.
        let latency = 2 * REACH + both_ramps - 2;
        Self {
            ceiling: 10f64.powf(ceiling_db / 20.0),
            release: 10f64.powf(RELEASE_DB_PER_SECOND / 20.0 / f64::from(sample_rate)),
            gain: 1.0,
            detector: TruePeak::new(),
            lowest: SlidingMinimum::new(latency + 1),
            ramps: [Ramp::new(ramp), Ramp::new(ramp)],
            full_cut: CUT_UNITS * (ramp * ramp) as f64,
            delay: vec![[0.0; 2]; latency],
            position: 0,
        }
    }

    /// Frames of delay, constant for the limiter's life.
    pub fn latency_frames(&self) -> usize {
        self.delay.len()
    }

    pub fn process(&mut self, interleaved: &mut [f64]) {
        for frame in interleaved.as_chunks_mut::<2>().0 {
            let gain = self.next_gain(*frame);
            std::mem::swap(frame, &mut self.delay[self.position]);
            self.position = (self.position + 1) % self.delay.len();
            *frame = frame.map(|sample| sample * gain);
        }
    }

    /// Takes the newest frame and returns the gain for the one leaving the
    /// delay.
    fn next_gain(&mut self, newest: [f64; 2]) -> f64 {
        let peak = self.detector.push(newest);
        let allowed = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        let released = self.gain.max(RELEASE_FLOOR) * self.release;
        self.gain = released.min(self.lowest.push(allowed));
        let cut = ((1.0 - self.gain) * CUT_UNITS).ceil() as u64;
        let cut = self.ramps.iter_mut().fold(cut, |cut, ramp| ramp.push(cut));
        1.0 - cut as f64 / self.full_cut
    }
}

/// Frames the interpolator looks at on each side of a point.
const REACH: usize = 24;
const TAPS: usize = 2 * REACH;

/// Finds peaks between samples: interpolates to four times the rate and puts
/// a parabola through the top points. Reads less than 0.05 dB low for steady
/// tones up to 0.45 times the sample rate.
struct TruePeak {
    /// Per tap, the weights for the points 1/4, 1/2 and 3/4 of the way from
    /// one sample to the next.
    weights: [[f64; 3]; TAPS],
    /// The last `TAPS` frames, written twice so they can be read in one slice.
    history: [[f64; 2]; 2 * TAPS],
    position: usize,
    /// The point just before the interval under test.
    before: [f64; 2],
}

impl TruePeak {
    fn new() -> Self {
        let mut weights = [[0.0; 3]; TAPS];
        for phase in 0..3 {
            let point = (REACH - 1) as f64 + (phase + 1) as f64 / 4.0;
            let weight = |tap: usize| windowed_sinc(point - tap as f64, REACH as f64);
            let sum: f64 = (0..TAPS).map(weight).sum();
            for (tap, row) in weights.iter_mut().enumerate() {
                row[phase] = weight(tap) / sum;
            }
        }
        Self {
            weights,
            history: [[0.0; 2]; 2 * TAPS],
            position: 0,
            before: [0.0; 2],
        }
    }

    /// The highest level from the sample `REACH` frames back to the next one.
    fn push(&mut self, frame: [f64; 2]) -> f64 {
        self.history[self.position] = frame;
        self.history[self.position + TAPS] = frame;
        self.position = (self.position + 1) % TAPS;
        let recent = &self.history[self.position..self.position + TAPS];

        let mut between = [[0.0; 3]; 2];
        for (frame, weights) in recent.iter().zip(&self.weights) {
            for (points, sample) in between.iter_mut().zip(frame) {
                for (point, weight) in points.iter_mut().zip(weights) {
                    *point += sample * weight;
                }
            }
        }

        let mut highest = 0.0f64;
        for (channel, [a, b, c]) in between.into_iter().enumerate() {
            let (from, to) = (recent[REACH - 1][channel], recent[REACH][channel]);
            let points = [self.before[channel], from, a, b, c, to];
            for three in points.windows(3) {
                highest = highest.max(top([three[0], three[1], three[2]]));
            }
            self.before[channel] = c;
        }
        highest
    }
}

/// The level at the middle point, or at the parabola's top if that point is
/// the highest of the three.
fn top([left, middle, right]: [f64; 3]) -> f64 {
    let level = middle.abs();
    let (left, right) = (left * middle.signum(), right * middle.signum());
    let curvature = 2.0 * level - left - right;
    if level >= left && level >= right && curvature > 0.0 {
        level + (right - left).powi(2) / (8.0 * curvature)
    } else {
        level
    }
}

/// A sinc under a Kaiser window that reaches zero crossings `reach` away.
fn windowed_sinc(x: f64, reach: f64) -> f64 {
    const BETA: f64 = 6.0;
    if x == 0.0 {
        return 1.0;
    }
    let inside = (1.0 - (x / reach).powi(2)).max(0.0);
    (PI * x).sin() / (PI * x) * bessel_i0(BETA * inside.sqrt()) / bessel_i0(BETA)
}

fn bessel_i0(x: f64) -> f64 {
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1..32 {
        term *= (x / 2.0 / f64::from(k)).powi(2);
        sum += term;
    }
    sum
}

/// The lowest of the last `window` values. Holds only those that can still
/// become the lowest, in rising order.
struct SlidingMinimum {
    window: u64,
    now: u64,
    candidates: VecDeque<(u64, f64)>,
}

impl SlidingMinimum {
    fn new(window: usize) -> Self {
        Self {
            window: window as u64,
            now: 0,
            candidates: VecDeque::with_capacity(window),
        }
    }

    fn push(&mut self, value: f64) -> f64 {
        let now = self.now;
        self.now += 1;
        let expired = |(at, _): &(u64, f64)| at + self.window <= now;
        if self.candidates.front().is_some_and(expired) {
            self.candidates.pop_front();
        }
        while self.candidates.back().is_some_and(|(_, v)| *v >= value) {
            self.candidates.pop_back();
        }
        self.candidates.push_back((now, value));
        self.candidates.front().map_or(value, |(_, v)| *v)
    }
}

/// The sum of the last values, as many as it was made for.
struct Ramp {
    values: Vec<u64>,
    position: usize,
    sum: u64,
}

impl Ramp {
    fn new(length: usize) -> Self {
        Self {
            values: vec![0; length],
            position: 0,
            sum: 0,
        }
    }

    fn push(&mut self, value: u64) -> u64 {
        let oldest = std::mem::replace(&mut self.values[self.position], value);
        self.position = (self.position + 1) % self.values.len();
        self.sum = self.sum + value - oldest;
        self.sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CEILING_DB: f64 = -1.0;

    fn ceiling() -> f64 {
        10f64.powf(CEILING_DB / 20.0)
    }

    fn limited(sample_rate: u32, input: &[f64]) -> Vec<f64> {
        let mut output = input.to_vec();
        Limiter::new(sample_rate, CEILING_DB).process(&mut output);
        output
    }

    fn mono(samples: impl Iterator<Item = f64>) -> Vec<f64> {
        samples.flat_map(|s| [s, s]).collect()
    }

    fn sine(frames: usize, cycles_per_sample: f64, phase: f64) -> impl Iterator<Item = f64> {
        (0..frames).map(move |n| (2.0 * PI * cycles_per_sample * n as f64 + phase).sin())
    }

    /// Small, even and repeatable; only for making test signals.
    fn noise(seed: u64) -> impl FnMut() -> f64 {
        let mut state = seed;
        move || {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as f64 / (1u64 << 30) as f64 - 1.0
        }
    }

    /// The left channel's level between samples, measured apart from the
    /// limiter's own detector: 16 points per sample, 128 taps.
    fn true_peak(interleaved: &[f64]) -> f64 {
        const SIDE: usize = 64;
        let samples: Vec<f64> = interleaved.iter().step_by(2).copied().collect();
        let weights: Vec<Vec<f64>> = (0..16)
            .map(|point| {
                let at = (SIDE - 1) as f64 + f64::from(point) / 16.0;
                let weight = |tap| windowed_sinc(at - tap as f64, SIDE as f64);
                (0..2 * SIDE).map(weight).collect()
            })
            .collect();
        let mut highest = 0.0f64;
        for near in samples.windows(2 * SIDE) {
            for weights in &weights {
                let level: f64 = near.iter().zip(weights).map(|(s, w)| s * w).sum();
                highest = highest.max(level.abs());
            }
        }
        highest
    }

    fn db(level: f64) -> f64 {
        20.0 * level.log10()
    }

    #[test]
    fn loudness_picks_the_right_gain() {
        use Loudness::*;
        for (mode, track, album, expected) in [
            (Off, Some(-7.0), Some(-6.0), 0.0),
            (Track, Some(-7.0), Some(-6.0), -7.0),
            (Track, None, Some(-6.0), 0.0),
            (Album, Some(-7.0), Some(-6.0), -6.0),
            (Album, Some(-7.0), None, -7.0),
            (Album, Some(-7.0), Some(f32::NAN), -7.0),
            (Album, None, None, 0.0),
            (Track, Some(f32::NAN), None, 0.0),
            (Track, Some(-90.0), None, -24.0),
            (Track, Some(40.0), None, 12.0),
        ] {
            assert_eq!(gain_db(mode, track, album), expected, "{mode:?}");
        }
    }

    #[test]
    fn below_the_ceiling_only_the_delay_shows() {
        for sample_rate in [44_100, 96_000, 192_000] {
            let mut noise = noise(3);
            // Band-limited enough that no point between samples is higher
            // than the ceiling.
            let input: Vec<f64> = sine(20_000, 0.013, 0.4)
                .zip(sine(20_000, 0.11, 1.0))
                .flat_map(|(a, b)| {
                    let hiss = noise() * 0.05;
                    [0.5 * a + 0.2 * b + hiss, 0.8 * b]
                })
                .collect();
            let latency = Limiter::new(sample_rate, CEILING_DB).latency_frames();
            let output = limited(sample_rate, &input);
            assert!(output[..2 * latency].iter().all(|s| *s == 0.0));
            assert_eq!(output[2 * latency..], input[..input.len() - 2 * latency]);
        }
    }

    #[test]
    fn peaks_between_samples_stay_under_the_ceiling() {
        for cycles in [0.01, 0.1, 0.2, 0.25, 1.0 / 3.0, 0.4, 0.45] {
            for phase in [0.0, 0.3, PI / 4.0] {
                // Faded in, because a sudden start is not a tone: it reaches
                // up to Nyquist, where no two meters agree.
                let wave = sine(3_000, cycles, phase).enumerate();
                let input = mono(wave.map(|(n, s)| s * (n as f64 / 500.0).min(1.3)));
                let peak = true_peak(&limited(48_000, &input));
                let over = db(peak) - CEILING_DB;
                assert!(over < 0.05, "{cycles}, {phase}: {over} dB over");
            }
        }
    }

    #[test]
    fn a_peak_no_sample_shows_is_still_caught() {
        let input = mono(sine(6_000, 0.25, PI / 4.0).map(|s| s * 1.2));
        assert!(input.iter().all(|s| s.abs() < ceiling()));
        assert!(true_peak(&input) > 1.19);
        let output = limited(44_100, &input);
        let settled = true_peak(&output[4_000..]);
        assert!((db(settled) - CEILING_DB).abs() < 0.05, "{}", db(settled));
    }

    #[test]
    fn hard_material_never_goes_over() {
        for (sample_rate, seed) in [(44_100, 1), (48_000, 2), (96_000, 3)] {
            let mut noise = noise(seed);
            let mut low = [0.0; 2];
            let input: Vec<f64> = (0..15_000)
                .flat_map(|n| {
                    // Bursts up to 12 dB over, with sudden starts.
                    let level = if n / 1_700 % 3 == 0 { 4.0 } else { 0.3 };
                    let white = noise() * level;
                    low = [low[1], white];
                    let smooth = (low[0] + low[1]) / 2.0;
                    [smooth, -0.5 * smooth]
                })
                .collect();
            let output = limited(sample_rate, &input);
            let highest = output.iter().fold(0.0f64, |m, s| m.max(s.abs()));
            assert!(highest <= ceiling() * (1.0 + 1e-12), "{}", db(highest));
            let over = db(true_peak(&output)) - CEILING_DB;
            assert!(over < 0.1, "{over} dB over between samples");
        }
    }

    #[test]
    fn both_channels_get_the_same_gain() {
        let input: Vec<f64> = sine(8_000, 0.02, 0.0)
            .flat_map(|s| [0.25 * s, 2.0 * s])
            .collect();
        let output = limited(48_000, &input);
        let reduced = output.iter().fold(0.0f64, |m, s| m.max(s.abs()));
        assert!(reduced < 1.0);
        for frame in output.chunks_exact(2) {
            assert!((frame[0] * 8.0 - frame[1]).abs() < 1e-12);
        }
    }

    #[test]
    fn the_gain_glides_down_in_time_for_everything_that_shapes_a_peak() {
        const AT: usize = 3_000;
        let mut input = mono(std::iter::repeat_n(0.1, 12_000));
        input[2 * AT..][..2].fill(4.0);
        let latency = Limiter::new(48_000, CEILING_DB).latency_frames();
        let output = limited(48_000, &input);
        let pairs = output[2 * latency..].iter().zip(&input).step_by(2);
        let gains: Vec<f64> = pairs.map(|(after, before)| after / before).collect();
        for gain in &gains[AT + 1 - REACH..=AT + REACH] {
            assert!(*gain <= ceiling() / 4.0 + 1e-9, "{gain}");
        }
        assert!(gains.windows(2).all(|g| (g[1] - g[0]).abs() < 0.01));
    }

    #[test]
    fn it_becomes_transparent_again_after_a_peak() {
        let mut input = mono(sine(100_000, 0.01, 0.0).map(|s| s * 0.5));
        for sample in &mut input[2_000..2_400] {
            *sample *= 4.0;
        }
        let latency = Limiter::new(48_000, CEILING_DB).latency_frames();
        let output = limited(48_000, &input);
        let same =
            |from: usize| output[2 * latency + from..] == input[from..input.len() - 2 * latency];
        assert!(!same(0));
        assert!(same(60_000));
    }

    #[test]
    fn infinity_does_not_silence_what_follows() {
        let mut input = mono(sine(200_000, 0.01, 0.0).map(|s| s * 0.5));
        input[100] = f64::INFINITY;
        input[301] = f64::NAN;
        let latency = Limiter::new(44_100, CEILING_DB).latency_frames();
        let output = limited(44_100, &input);
        let last = input.len() - 1_000;
        assert_eq!(output[last..], input[last - 2 * latency..][..1_000]);
    }

    #[test]
    fn block_size_makes_no_difference() {
        let input = mono(sine(5_000, 0.03, 0.0).map(|s| s * 2.0));
        let whole = limited(48_000, &input);
        let mut pieces = input;
        let mut limiter = Limiter::new(48_000, CEILING_DB);
        for block in pieces.chunks_mut(2 * 37) {
            limiter.process(block);
        }
        assert_eq!(whole, pieces);
    }
}
