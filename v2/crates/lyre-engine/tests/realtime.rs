//! The callback neither allocates nor frees, whatever goes on around it.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::player::{device, load, track};
use common::{Tap, files, full_scale};
use lyre_engine::sim::BTD_700;
use lyre_engine::{
    DeviceError, DeviceEvent, DeviceId, DeviceInfo, Engine, EngineConfig, OutputBackend,
    OutputStream, PlayState, Renderer,
};
use lyre_signal::DeviceFormat;

/// Leaves the renderer where the test can call it by hand.
#[derive(Default)]
struct ByHand {
    renderer: Arc<Mutex<Option<Renderer>>>,
}

struct Stream(Arc<Mutex<Option<Renderer>>>);

impl OutputBackend for ByHand {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        Ok(vec![device("dongle", BTD_700)])
    }

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError> {
        Ok(Some(DeviceId("dongle".into())))
    }

    fn open(
        &self,
        _device: &DeviceId,
        _format: DeviceFormat,
        _exclusive: bool,
        renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError> {
        *self.renderer.lock().unwrap() = Some(renderer);
        Ok(Box::new(Stream(Arc::clone(&self.renderer))))
    }

    fn on_event(&self, _callback: Box<dyn Fn(DeviceEvent) + Send + Sync>) {}
}

impl OutputStream for Stream {
    fn start(&mut self) -> Result<(), DeviceError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), DeviceError> {
        Ok(())
    }

    fn latency_frames(&self) -> u32 {
        300
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

#[test]
fn the_callback_never_touches_the_heap() {
    let backend = Arc::new(ByHand::default());
    let quieter = |volume: f32| EngineConfig {
        volume,
        ..EngineConfig::default()
    };
    let engine = Engine::new(backend.clone(), quieter(0.5), Box::new(|_| {}));

    let mut block = vec![0.0; 2 * 512];
    let mut sounding = 0;
    let mut run = |blocks: usize| {
        for _ in 0..blocks {
            let mut held = backend.renderer.lock().unwrap();
            if let Some(renderer) = held.as_mut() {
                let heap = allocation_counter::measure(|| renderer.render(&mut block));
                assert_eq!((heap.count_total, heap.count_current), (0, 0), "{heap:?}");
                sounding += usize::from(block.iter().any(|s| *s != 0.0));
            }
            drop(held);
            // About five times as fast as a device would.
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    let samples = full_scale(400_000, 16, 1);
    let long = files::wav(&samples, 44_100, 16);
    let short = files::wav(&samples[..60_000], 44_100, 16);
    engine.play(track(1, long.clone(), "wav"));
    while engine.snapshot().state != PlayState::Playing {
        std::thread::yield_now();
    }
    run(20);
    for volume in [0.6, 0.7, 0.8] {
        engine.configure(quieter(volume));
        run(12);
    }
    engine.seek(Duration::from_secs(4));
    run(30);
    engine.pause();
    run(5);
    engine.resume();
    run(10);
    // A short track, the one after it replaced and replaced again.
    engine.play(track(2, short.clone(), "wav"));
    for entry in 3..6 {
        engine.set_next(Some(track(entry, short.clone(), "wav")));
        run(10);
    }
    run(80);
    // Runs dry in the middle and goes on.
    let (tap, source) = Tap::new(long, 200_000);
    engine.play(load(9, source, "wav"));
    while engine.snapshot().underruns == 0 {
        run(1);
    }
    run(20);
    tap.open();
    while engine.snapshot().state != PlayState::Playing {
        run(1);
    }
    run(50);
    engine.stop();
    run(5);
    assert!(sounding > 50, "only {sounding} blocks had sound in them");
}
