//! A device that exists only in memory, stepped by the test. It records every
//! frame it is given, so tests compare samples rather than call counts.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use lyre_signal::DeviceFormat;

use crate::device::{DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputBackend, OutputStream};
use crate::render::Renderer;
use crate::worker::{Msg, Progress};

/// The formats an HDB 630 owner's Mac lists over USB. For tests only; the
/// real list is always read from the device.
pub const HDB_630_USB: &[DeviceFormat] = &[
    DeviceFormat {
        sample_rate: 44_100,
        bits: 16,
    },
    DeviceFormat {
        sample_rate: 48_000,
        bits: 16,
    },
    DeviceFormat {
        sample_rate: 48_000,
        bits: 24,
    },
    DeviceFormat {
        sample_rate: 96_000,
        bits: 24,
    },
];

/// The BTD 700 dongle, from its published USB descriptors.
pub const BTD_700: &[DeviceFormat] = &[
    DeviceFormat {
        sample_rate: 44_100,
        bits: 16,
    },
    DeviceFormat {
        sample_rate: 44_100,
        bits: 24,
    },
    DeviceFormat {
        sample_rate: 48_000,
        bits: 16,
    },
    DeviceFormat {
        sample_rate: 48_000,
        bits: 24,
    },
    DeviceFormat {
        sample_rate: 96_000,
        bits: 24,
    },
];

/// Everything a device was given in one format, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    pub device: DeviceId,
    pub format: DeviceFormat,
    pub samples: Vec<f32>,
}

#[derive(Clone)]
pub struct SimBackend {
    shared: Arc<Mutex<Sim>>,
}

type Callback = Arc<dyn Fn(DeviceEvent) + Send + Sync>;

#[derive(Default)]
struct Sim {
    devices: Vec<DeviceInfo>,
    default: Option<DeviceId>,
    refusals: Vec<(DeviceFormat, usize)>,
    recordings: Vec<Recording>,
    open: Option<Open>,
    engine: Option<Sender<Msg>>,
    callback: Option<Callback>,
    latency: u32,
    patience: Duration,
}

#[derive(Clone)]
struct Open {
    renderer: Arc<Mutex<Renderer>>,
    recording: usize,
    started: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SimBackend {
    /// The first device is the default.
    pub fn new(devices: Vec<DeviceInfo>) -> Arc<Self> {
        let sim = Sim {
            default: devices.first().map(|d| d.id.clone()),
            devices,
            patience: Duration::from_secs(2),
            ..Sim::default()
        };
        Arc::new(Self {
            shared: Arc::new(Mutex::new(sim)),
        })
    }

    /// Runs the open, started stream's callback for `frames`, `block` at a
    /// time, as fast as it can. Time stands still while the engine still has
    /// to decode or to open a stream, up to the limit `set_patience` sets;
    /// after that the callback runs dry. Returns early once the engine no
    /// longer wants to play.
    pub fn run(&self, frames: usize, block: usize) {
        let mut left = frames;
        let mut buffer = vec![0.0; 2 * block];
        let mut patient = true;
        while left > 0 {
            let count = left.min(block);
            let Some(open) = self.wait_for_audio(count, &mut patient) else {
                return;
            };
            let samples = &mut buffer[..2 * count];
            lock(&open.renderer).render(samples);
            lock(&self.shared).recordings[open.recording]
                .samples
                .extend_from_slice(samples);
            left -= count;
        }
        self.nudge();
    }

    /// Lets the engine catch up, then returns the running stream.
    fn wait_for_audio(&self, frames: usize, patient: &mut bool) -> Option<Open> {
        let patience = lock(&self.shared).patience;
        // Without the time the engine itself takes to answer.
        let mut waited = Duration::ZERO;
        loop {
            let progress = self.nudge();
            let is_done = progress.is_some_and(|p| !p.wants_sound);
            let open = lock(&self.shared).open.clone().filter(|open| open.started);
            if let Some(open) = &open {
                let is_decoding = progress.is_some_and(|p| p.is_decoding);
                let ready = !is_decoding && lock(&open.renderer).can_fill(frames);
                *patient |= ready;
                if ready || is_done || !*patient {
                    return Some(open.clone());
                }
            } else if is_done {
                return None;
            }
            if waited >= patience {
                *patient = false;
                return open;
            }
            let pause = Instant::now();
            thread::sleep(Duration::from_micros(200));
            waited += pause.elapsed();
        }
    }

    /// Waits until the engine has seen everything up to now. None without an
    /// engine.
    fn nudge(&self) -> Option<Progress> {
        let engine = lock(&self.shared).engine.clone()?;
        let (reply, answer) = crossbeam_channel::bounded(1);
        engine.send(Msg::Nudge(reply)).ok()?;
        answer.recv_timeout(Duration::from_secs(5)).ok()
    }

    /// One per stream opened, in order.
    pub fn recordings(&self) -> Vec<Recording> {
        lock(&self.shared).recordings.clone()
    }

    /// Frames between the callback and the ear, for streams opened from now on.
    pub fn set_latency(&self, frames: u32) {
        lock(&self.shared).latency = frames;
    }

    /// How long `run` waits for audio that is late before it plays silence.
    pub fn set_patience(&self, patience: Duration) {
        lock(&self.shared).patience = patience;
    }

    /// The next device in the list becomes the default, as on a Mac.
    pub fn unplug(&self, device: &DeviceId) {
        let mut sim = lock(&self.shared);
        sim.devices.retain(|d| d.id != *device);
        let was_default = sim.default.as_ref() == Some(device);
        if was_default {
            sim.default = sim.devices.first().map(|d| d.id.clone());
        }
        // A callback without a device never runs again.
        if let Some(open) = &mut sim.open {
            open.started = false;
        }
        drop(sim);
        if was_default {
            self.report(DeviceEvent::DefaultChanged);
        }
        self.report(DeviceEvent::ListChanged);
        self.report(DeviceEvent::Lost(device.clone()));
    }

    /// Adds a device at the end of the list.
    pub fn plug_in(&self, device: DeviceInfo) {
        lock(&self.shared).devices.push(device);
        self.report(DeviceEvent::ListChanged);
    }

    pub fn set_default(&self, device: &DeviceId) {
        lock(&self.shared).default = Some(device.clone());
        self.report(DeviceEvent::DefaultChanged);
    }

    /// Makes the next `count` attempts to open this format fail.
    pub fn refuse(&self, format: DeviceFormat, count: usize) {
        lock(&self.shared).refusals.push((format, count));
    }

    fn report(&self, event: DeviceEvent) {
        let callback = lock(&self.shared).callback.clone();
        if let Some(callback) = callback {
            callback(event);
        }
    }
}

impl OutputBackend for SimBackend {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        Ok(lock(&self.shared).devices.clone())
    }

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError> {
        Ok(lock(&self.shared).default.clone())
    }

    fn open(
        &self,
        device: &DeviceId,
        format: DeviceFormat,
        _exclusive: bool,
        renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError> {
        let mut sim = lock(&self.shared);
        sim.engine = Some(renderer.worker());
        let refused = DeviceError::FormatRefused(format.sample_rate, format.bits);
        let info = sim.devices.iter().find(|d| d.id == *device);
        let known = info.ok_or(DeviceError::Gone)?.formats.contains(&format);
        let refusal = sim
            .refusals
            .iter_mut()
            .find(|(f, left)| *f == format && *left > 0);
        if let Some((_, left)) = refusal {
            *left -= 1;
            return Err(refused);
        }
        if !known {
            return Err(refused);
        }
        if sim.open.is_some() {
            return Err(DeviceError::Busy);
        }
        sim.recordings.push(Recording {
            device: device.clone(),
            format,
            samples: Vec::new(),
        });
        sim.open = Some(Open {
            renderer: Arc::new(Mutex::new(renderer)),
            recording: sim.recordings.len() - 1,
            started: false,
        });
        Ok(Box::new(SimStream {
            shared: Arc::clone(&self.shared),
            latency: sim.latency,
        }))
    }

    fn on_event(&self, callback: Box<dyn Fn(DeviceEvent) + Send + Sync>) {
        lock(&self.shared).callback = Some(callback.into());
    }
}

struct SimStream {
    shared: Arc<Mutex<Sim>>,
    latency: u32,
}

impl SimStream {
    fn set_started(&self, started: bool) -> Result<(), DeviceError> {
        let mut sim = lock(&self.shared);
        let open = sim.open.as_mut().ok_or(DeviceError::Gone)?;
        open.started = started;
        let renderer = Arc::clone(&open.renderer);
        drop(sim);
        // Waits for a callback that is still running.
        drop(lock(&renderer));
        Ok(())
    }
}

impl OutputStream for SimStream {
    fn start(&mut self) -> Result<(), DeviceError> {
        self.set_started(true)
    }

    fn stop(&mut self) -> Result<(), DeviceError> {
        self.set_started(false)
    }

    fn latency_frames(&self) -> u32 {
        self.latency
    }
}

impl Drop for SimStream {
    fn drop(&mut self) {
        let open = lock(&self.shared).open.take();
        if let Some(open) = open {
            drop(lock(&open.renderer));
        }
    }
}
