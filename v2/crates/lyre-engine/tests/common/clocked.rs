//! A device that calls back by itself, in real time.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lyre_engine::{
    DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputBackend, OutputStream, Renderer,
};
use lyre_signal::DeviceFormat;

use super::player::device;

const BLOCK: usize = 64;

pub struct Clocked {
    info: DeviceInfo,
    open: Arc<AtomicUsize>,
    running: Arc<AtomicUsize>,
    heard: Arc<Mutex<Vec<f32>>>,
}

impl Clocked {
    pub fn new(formats: &[DeviceFormat]) -> Arc<Self> {
        Arc::new(Self {
            info: device("clocked", formats),
            open: Arc::default(),
            running: Arc::default(),
            heard: Arc::default(),
        })
    }

    pub fn is_open(&self) -> bool {
        self.open.load(SeqCst) > 0
    }

    pub fn is_running(&self) -> bool {
        self.running.load(SeqCst) > 0
    }

    /// Everything played so far, over all streams.
    pub fn heard(&self) -> Vec<f32> {
        self.heard.lock().unwrap().clone()
    }
}

struct Stream {
    renderer: Arc<Mutex<Renderer>>,
    period: Duration,
    open: Arc<AtomicUsize>,
    running: Arc<AtomicUsize>,
    heard: Arc<Mutex<Vec<f32>>>,
    thread: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl OutputBackend for Clocked {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        Ok(vec![self.info.clone()])
    }

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError> {
        Ok(Some(self.info.id.clone()))
    }

    fn open(
        &self,
        _device: &DeviceId,
        format: DeviceFormat,
        _exclusive: bool,
        renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError> {
        self.open.fetch_add(1, SeqCst);
        Ok(Box::new(Stream {
            renderer: Arc::new(Mutex::new(renderer)),
            period: Duration::from_secs(BLOCK as u64) / format.sample_rate,
            open: Arc::clone(&self.open),
            running: Arc::clone(&self.running),
            heard: Arc::clone(&self.heard),
            thread: None,
        }))
    }

    fn on_event(&self, _callback: Box<dyn Fn(DeviceEvent) + Send + Sync>) {}
}

impl OutputStream for Stream {
    fn start(&mut self) -> Result<(), DeviceError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, renderer) = (Arc::clone(&stop), Arc::clone(&self.renderer));
        let (heard, period) = (Arc::clone(&self.heard), self.period);
        self.running.fetch_add(1, SeqCst);
        let thread = thread::spawn(move || {
            let mut due = Instant::now();
            let mut block = [0.0; 2 * BLOCK];
            while !stopped.load(SeqCst) {
                renderer.lock().unwrap().render(&mut block);
                heard.lock().unwrap().extend_from_slice(&block);
                due += period;
                thread::sleep(due.saturating_duration_since(Instant::now()));
            }
        });
        self.thread = Some((stop, thread));
        Ok(())
    }

    fn stop(&mut self) -> Result<(), DeviceError> {
        if let Some((stop, thread)) = self.thread.take() {
            stop.store(true, SeqCst);
            thread.join().unwrap();
            self.running.fetch_sub(1, SeqCst);
        }
        Ok(())
    }

    fn latency_frames(&self) -> u32 {
        0
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop().unwrap();
        self.open.fetch_sub(1, SeqCst);
    }
}
