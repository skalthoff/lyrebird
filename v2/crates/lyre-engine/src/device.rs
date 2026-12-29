//! What the engine needs from an audio device. Core Audio implements this in
//! `lyre-output`; tests use `sim::SimBackend`.

use lyre_signal::DeviceFormat;

use crate::render::Renderer;

/// Stable across reconnects (a Core Audio device UID).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DeviceId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    BuiltIn,
    Usb,
    Bluetooth,
    AirPlay,
    Virtual,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub transport: Transport,
    /// Stereo output formats, read from the device.
    pub formats: Vec<DeviceFormat>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeviceError {
    #[error("the output device is gone")]
    Gone,
    #[error("another app has exclusive use of the output device")]
    Busy,
    /// The device didn't confirm the format in time.
    #[error("the output device did not switch to {0} Hz, {1}-bit")]
    FormatRefused(u32, u8),
    #[error("output device error: {0}")]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    ListChanged,
    DefaultChanged,
    /// The device under an open stream went away.
    Lost(DeviceId),
    /// Something else changed the rate or format under an open stream.
    FormatChanged(DeviceId),
}

pub trait OutputBackend: Send + Sync {
    fn devices(&self) -> Result<Vec<DeviceInfo>, DeviceError>;

    fn default_device(&self) -> Result<Option<DeviceId>, DeviceError>;

    /// Sets the format, waits until the device reports it, and prepares a
    /// stream that is not yet running. On an error the device is left as it
    /// was found.
    fn open(
        &self,
        device: &DeviceId,
        format: DeviceFormat,
        exclusive: bool,
        renderer: Renderer,
    ) -> Result<Box<dyn OutputStream>, DeviceError>;

    /// Called from any thread except the real-time one.
    fn on_event(&self, callback: Box<dyn Fn(DeviceEvent) + Send + Sync>);
}

/// Dropping a stream stops it, releases exclusive use and restores the
/// device's earlier format.
pub trait OutputStream: Send {
    fn start(&mut self) -> Result<(), DeviceError>;
    /// Returns once the callback can no longer run.
    fn stop(&mut self) -> Result<(), DeviceError>;
    /// Frames between the callback and the device's output, as the system
    /// reports it. Leaves out any wireless hop after the device.
    fn latency_frames(&self) -> u32;
}
