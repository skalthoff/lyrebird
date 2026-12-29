//! Nothing in the signal path may touch the heap once it is set up. The
//! counting allocator is global, so it lives in a test binary of its own.

use lyre_signal::dither::Dither;
use lyre_signal::eq::{Band, BandKind, EqCurve, Equalizer};
use lyre_signal::gain::Limiter;

/// Counts allocations and frees on this thread.
fn heap_use(run: impl FnOnce()) -> (u64, i64) {
    let info = allocation_counter::measure(run);
    (info.count_total, info.count_current)
}

#[test]
fn process_never_allocates_or_frees() {
    let curve = EqCurve {
        preamp_db: 6.0,
        bands: [BandKind::LowShelf, BandKind::Peak, BandKind::HighShelf]
            .map(|kind| Band {
                kind,
                hz: 1_000.0,
                gain_db: 6.0,
                q: 0.7,
            })
            .to_vec(),
    };
    for sample_rate in [44_100, 96_000, 192_000] {
        let mut eq = Equalizer::new(&curve, sample_rate);
        let mut limiter = Limiter::new(sample_rate, -1.0);
        let mut dither = Dither::new(24, 1);

        // Rising peaks, falling peaks and silence, so the limiter's queue goes
        // through both its longest and its shortest states.
        let mut samples: Vec<f64> = (0..100_000)
            .map(|n| {
                let swell = (f64::from(n) / 9_000.0).sin().max(0.0);
                2.0 * swell * (f64::from(n) * 0.05).sin()
            })
            .collect();
        let mut output = vec![0.0f32; samples.len()];

        let used = heap_use(|| {
            for (block, out) in samples.chunks_mut(1_022).zip(output.chunks_mut(1_022)) {
                eq.process(block);
                limiter.process(block);
                dither.process(block, out);
            }
        });
        assert_eq!(used, (0, 0), "at {sample_rate} Hz");
        assert!(output.iter().any(|s| *s != 0.0));
    }
}

#[test]
fn the_counter_sees_allocations() {
    let used = heap_use(|| drop(std::hint::black_box(vec![0u8; 64])));
    assert_eq!(used, (1, 0));
}
