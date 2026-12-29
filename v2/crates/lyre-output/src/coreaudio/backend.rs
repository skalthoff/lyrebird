//! The system's list of devices, and the way to open one.

use std::sync::Arc;
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchRetained, DispatchTime};
use lyre_engine::{
    DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputBackend, OutputStream, Renderer,
};
use lyre_signal::DeviceFormat;
use objc2_core_audio::{
    AudioHardwarePowerHint, AudioObjectID, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyPowerHint, kAudioObjectUnknown,
};
use parking_lot::Mutex;

use super::device::{self, SYSTEM, Stream};
use super::property::{Listener, Property};

/// How long a new default device waits to be announced. When headphones are
/// unplugged, the speakers may become the default before the headphones are
/// gone, and music that follows the default would go on through them.
const SETTLE: Duration = Duration::from_millis(500);

pub(super) type Callback = Arc<dyn Fn(DeviceEvent) + Send + Sync>;

/// Everyone who wants to hear about device changes.
#[derive(Default)]
pub(super) struct Events {
    callbacks: Mutex<Vec<Callback>>,
}

impl Events {
    pub fn subscribe(&self, callback: Callback) {
        self.callbacks.lock().push(callback);
    }

    pub fn send(&self, event: &DeviceEvent) {
        // Copied out first, so that a callback may call back into this module.
        let callbacks = self.callbacks.lock().clone();
        for callback in callbacks {
            callback(event.clone());
        }
    }
}

/// The Mac's output devices.
pub struct CoreAudio {
    events: Arc<Events>,
    _queue: DispatchRetained<DispatchQueue>,
    _listeners: Vec<Listener>,
}

impl CoreAudio {
    /// Without its notifications the system can still list and play, so a
    /// failure to subscribe is only logged.
    pub fn new() -> Arc<Self> {
        // Saves power by making callbacks longer and rarer. That costs latency,
        // which a player with seconds of audio in its buffer can afford.
        let hint = AudioHardwarePowerHint::FavorSavingPower.0;
        if let Err(error) =
            Property::global(SYSTEM, kAudioHardwarePropertyPowerHint).set::<u32>(&hint)
        {
            tracing::debug!(%error, "the system did not take the power hint");
        }

        let events = Arc::new(Events::default());
        let queue = DispatchQueue::new("lyrebird.output.devices", None);
        let list_changed = {
            let events = Arc::clone(&events);
            move || events.send(&DeviceEvent::ListChanged)
        };
        let default_changed = {
            let (events, later) = (Arc::clone(&events), queue.clone());
            move || {
                let events = Arc::clone(&events);
                let announce = move || events.send(&DeviceEvent::DefaultChanged);
                let when = DispatchTime::try_from(SETTLE).unwrap_or(DispatchTime::NOW);
                let _ = later.after(when, announce);
            }
        };
        let listeners = [
            Property::global(SYSTEM, kAudioHardwarePropertyDevices).listen(&queue, list_changed),
            Property::global(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice)
                .listen(&queue, default_changed),
        ]
        .into_iter()
        .filter_map(|listener| {
            listener
                .inspect_err(|error| tracing::warn!(%error, "device changes will go unnoticed"))
                .ok()
        })
        .collect();
        Arc::new(Self {
            events,
            _queue: queue,
            _listeners: listeners,
        })
    }
}

impl OutputBackend for CoreAudio {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        let ids =
            Property::global(SYSTEM, kAudioHardwarePropertyDevices).list::<AudioObjectID>()?;
        let mut devices = Vec::new();
        for id in ids {
            match device::describe(id) {
                Ok(info) => devices.extend(info),
                // Often a device that was unplugged a moment ago. It must not
                // hide the others.
                Err(error) => tracing::debug!(id, %error, "skipped an audio device"),
            }
        }
        Ok(devices)
    }

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError> {
        let id = Property::global(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice)
            .get::<AudioObjectID>()?;
        if id == kAudioObjectUnknown {
            return Ok(None);
        }
        device::id_of(id).map(Some)
    }

    fn open(
        &self,
        device: &DeviceId,
        format: DeviceFormat,
        exclusive: bool,
        renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError> {
        let stream = Stream::open(device, format, exclusive, renderer, &self.events)?;
        Ok(Box::new(stream))
    }

    fn on_event(&self, callback: Box<dyn Fn(DeviceEvent) + Send + Sync>) {
        self.events.subscribe(Arc::from(callback));
    }
}
