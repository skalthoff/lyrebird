//! A device that exists only in memory, stepped by the test. It records every
//! frame it is given, so tests compare samples rather than call counts.

use std::sync::Arc;

use lyre_signal::DeviceFormat;

use crate::device::{DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputBackend, OutputStream};
use crate::render::Renderer;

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
pub struct SimBackend {}

impl SimBackend {
    /// The first device is the default.
    pub fn new(_devices: Vec<DeviceInfo>) -> Arc<Self> {
        todo!()
    }

    /// Runs the open, started stream's callback for `frames`, `block` at a
    /// time, as fast as it can.
    pub fn run(&self, _frames: usize, _block: usize) {
        todo!()
    }

    pub fn recordings(&self) -> Vec<Recording> {
        todo!()
    }

    pub fn unplug(&self, _device: &DeviceId) {
        todo!()
    }

    pub fn set_default(&self, _device: &DeviceId) {
        todo!()
    }

    /// Makes the next `count` attempts to open this format fail.
    pub fn refuse(&self, _format: DeviceFormat, _count: usize) {
        todo!()
    }
}

impl OutputBackend for SimBackend {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        todo!()
    }

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError> {
        todo!()
    }

    fn open(
        &self,
        _device: &DeviceId,
        _format: DeviceFormat,
        _exclusive: bool,
        _renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError> {
        todo!()
    }

    fn on_event(&self, _callback: Box<dyn Fn(DeviceEvent) + Send + Sync>) {
        todo!()
    }
}
