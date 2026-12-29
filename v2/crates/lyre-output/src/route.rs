//! Which of the known routes a device is, and what the listener gets from it.
//!
//! macOS only sees the first hop. Over the dongle it sends lossless PCM to a
//! USB device that then re-encodes it, so a player that looks no further would
//! call a lossy link lossless.

use lyre_engine::DeviceInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// The headphones on a USB-C cable.
    HdbUsb,
    /// The bundled BTD 700 dongle.
    HdbDongle,
    /// The headphones on the Mac's own Bluetooth.
    HdbBluetooth,
    HeadphoneJack,
    Speakers,
    Other,
}

/// The last hop to the listener's ears that carries digital audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Lossless,
    /// Re-encoded on the way, whatever the device's own format says.
    Lossy,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub kind: RouteKind,
    pub link: Link,
    /// Extra delay after the system's reported latency, for lyrics and
    /// visuals, in milliseconds.
    pub extra_latency_ms: u32,
}

pub fn classify(_device: &DeviceInfo) -> Route {
    todo!()
}

/// Which device to prefer when more than one of these is connected: cable,
/// then dongle, then the Mac's own Bluetooth.
pub fn preferred(_devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    todo!()
}
