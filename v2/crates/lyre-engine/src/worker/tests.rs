//! A worker without its thread, so that a test decides what happens between
//! two of its steps.

use std::io::Cursor;
use std::sync::Mutex;

use super::*;
use crate::device::Transport;
use crate::engine::EntryId;
use crate::sim::BTD_700;

type Slot = Arc<Mutex<Option<Renderer>>>;

#[derive(Default)]
struct ByHand {
    renderer: Slot,
    refused: Vec<DeviceFormat>,
    opened: Mutex<Vec<DeviceFormat>>,
}

struct Stream(Slot);

impl OutputBackend for ByHand {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        Ok(vec![DeviceInfo {
            id: DeviceId("dongle".into()),
            name: "dongle".into(),
            transport: Transport::Usb,
            formats: BTD_700.to_vec(),
        }])
    }

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError> {
        Ok(Some(DeviceId("dongle".into())))
    }

    fn open(
        &self,
        _device: &DeviceId,
        format: DeviceFormat,
        _exclusive: bool,
        renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError> {
        if self.refused.contains(&format) {
            return Err(DeviceError::FormatRefused(format.sample_rate, format.bits));
        }
        self.opened.lock().unwrap().push(format);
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
        0
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

struct Bench {
    worker: Worker,
    backend: Arc<ByHand>,
    events: Receiver<EngineEvent>,
}

impl Bench {
    fn new(backend: ByHand) -> Self {
        let backend = Arc::new(backend);
        let (events, received) = crossbeam_channel::unbounded();
        let channel = crossbeam_channel::unbounded();
        let config = EngineConfig::default();
        let worker = Worker::new(backend.clone(), config, channel, events, Arc::default());
        Self {
            worker,
            backend,
            events: received,
        }
    }

    /// One command, and everything the decoders have to say to it.
    fn send(&mut self, message: Msg) {
        self.worker.handle(message);
        self.worker.step();
        while self.worker.timeline.tracks.iter().any(Track::is_decoding) {
            let fed = self.worker.inbox.recv_timeout(Duration::from_secs(5));
            self.worker.handle(fed.unwrap());
            self.worker.step();
        }
    }

    /// The callback runs, and nobody tells the worker.
    fn render(&self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; 2 * frames];
        if let Some(renderer) = self.backend.renderer.lock().unwrap().as_mut() {
            renderer.render(&mut out);
        }
        out
    }
}

fn is_failure(event: &EngineEvent) -> bool {
    matches!(event, EngineEvent::TrackFailed { .. })
}

/// Nearly silent, as a WAV file.
fn wav(frames: u32, rate: u32) -> TrackLoad {
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
    bytes[4..8].copy_from_slice(&(36 + 4 * frames).to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((4 * rate).to_le_bytes());
    bytes.extend([4, 0, 16, 0]);
    bytes.extend(b"data");
    bytes.extend((4 * frames).to_le_bytes());
    bytes.resize(bytes.len() + 4 * frames as usize, 1);
    TrackLoad {
        entry: EntryId(u64::from(frames)),
        source: Box::new(Cursor::new(bytes)),
        extension: Some("wav".into()),
        gain_db: 0.0,
        start: Duration::ZERO,
        fade_in: Duration::ZERO,
    }
}

#[test]
fn silence_that_comes_right_after_a_look_is_not_missed() {
    let mut bench = Bench::new(ByHand::default());
    bench.send(Msg::Play(wav(100_000, 44_100)));
    bench.render(4_000);
    bench.send(Msg::Pause);
    // The ramp ends now, after the worker looked and before it sleeps.
    bench.render(1_000);
    assert!(bench.worker.next_wake().is_some(), "the device runs on");
    bench.worker.step();
    assert!(bench.worker.out.as_ref().is_some_and(|out| !out.running));
    assert_eq!(bench.worker.next_wake(), None);

    bench.send(Msg::Resume);
    bench.render(4_000);
    // Another rate, so the device has to fall silent before it opens again.
    bench.send(Msg::Play(wav(100_001, 48_000)));
    bench.render(1_000);
    assert!(bench.worker.next_wake().is_some(), "it never opens");
    bench.worker.step();
    assert_eq!(bench.backend.opened.lock().unwrap().len(), 2);

    // And at the end of the queue.
    bench.render(4_000);
    bench.send(Msg::Seek(Duration::from_secs(9)));
    bench.render(1_000);
    assert!(bench.worker.next_wake().is_some(), "it never closes");
    bench.worker.step();
    assert!(bench.worker.out.is_none());
}

#[test]
fn the_device_is_let_go_when_the_queue_ends_during_a_pause() {
    let mut bench = Bench::new(ByHand::default());
    bench.send(Msg::Play(wav(100_000, 44_100)));
    bench.render(4_000);
    bench.send(Msg::Pause);
    bench.render(1_000);
    bench.worker.step();
    bench.send(Msg::Seek(Duration::from_secs(9)));
    assert_eq!(bench.worker.want, Want::Stopped);
    assert!(bench.worker.out.is_none());
}

#[test]
fn a_format_the_device_refused_is_not_tried_again_for_a_new_volume() {
    let mut bench = Bench::new(ByHand {
        refused: vec![BTD_700[0]],
        ..ByHand::default()
    });
    bench.send(Msg::Play(wav(100_000, 44_100)));
    bench.render(4_000);
    for volume in [0.5, 1.0] {
        bench.send(Msg::Configure(EngineConfig {
            volume,
            ..EngineConfig::default()
        }));
        bench.render(4_000);
        bench.worker.step();
        assert_eq!(bench.backend.opened.lock().unwrap().len(), 1, "{volume}");
    }
}

#[test]
fn a_seek_does_not_bring_back_a_file_that_failed() {
    let mut bench = Bench::new(ByHand::default());
    let mut broken = wav(1_000, 44_100);
    broken.source = Box::new(Cursor::new(vec![7; 100]));
    bench.worker.handle(Msg::Play(broken));
    // Its failure and the seek arrive together.
    let failed = bench.worker.inbox.recv_timeout(Duration::from_secs(5));
    bench.worker.handle(failed.unwrap());
    bench.worker.handle(Msg::Seek(Duration::ZERO));
    bench.worker.step();
    assert_eq!(bench.worker.want, Want::Stopped);
    let failed = bench.events.try_iter().filter(is_failure);
    assert_eq!(failed.count(), 1);
}

#[test]
fn a_longer_buffer_does_not_let_the_ring_run_dry() {
    let mut bench = Bench::new(ByHand::default());
    bench.send(Msg::Play(wav(44_100 * 30, 44_100)));
    bench.render(4_000);
    bench.send(Msg::Configure(EngineConfig {
        buffer: Duration::from_secs(10),
        ..EngineConfig::default()
    }));
    let worker = &mut bench.worker;
    let left = worker.writer.as_ref().unwrap().pos - worker.now();
    let wait = worker.next_wake().unwrap();
    assert!(
        wait < time_of(left, 44_100) * 3 / 4,
        "sleeps {wait:?} with {:?} left",
        time_of(left, 44_100)
    );
}

#[test]
fn many_messages_at_once_do_not_put_the_worker_to_sleep_for_longer() {
    let mut bench = Bench::new(ByHand::default());
    bench.send(Msg::Play(wav(44_100, 44_100)));
    // Another 50 ms, and the track is over.
    bench.render(44_100 - 2_205);
    for _ in 0..20 {
        bench.worker.step();
        bench.worker.next_wake();
    }
    let wait = bench.worker.next_wake().unwrap();
    assert!(wait < Duration::from_millis(60), "sleeps {wait:?}");
}
