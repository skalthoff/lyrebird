//! Which of the known routes a device is, and what the listener gets from it.
//!
//! macOS only sees the first hop. Over the dongle it sends lossless PCM to a
//! USB device that then re-encodes it, so a player that looks no further would
//! call a lossy link lossless.

use lyre_engine::{DeviceInfo, Transport};

const HEADPHONES: &str = "HDB 630";
const DONGLE: &str = "BTD 700";

// Fixed on Apple silicon, unlike the names, which follow the system language.
const JACK_UID: &str = "BuiltInHeadphoneOutputDevice";
const SPEAKERS_UID: &str = "BuiltInSpeakerDevice";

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

/// Goes by exact name and transport together: the headphones carry the same
/// name on the cable and over Bluetooth, and anyone can rename a device.
pub fn classify(device: &DeviceInfo) -> Route {
    let name = device.name.as_str();
    let (kind, link, extra_latency_ms) = match device.transport {
        // Sennheiser's HDB 630 FAQ gives 40 ms as the most USB audio takes.
        Transport::Usb if name == HEADPHONES => (RouteKind::HdbUsb, Link::Lossless, 40),
        // About 80 ms for aptX Adaptive, from the same FAQ and from Qualcomm.
        // RTINGS measured a little under 100 ms for the whole path.
        Transport::Usb if name == DONGLE => (RouteKind::HdbDongle, Link::Lossy, 80),
        // The system runs this radio itself and may already count some of its
        // delay. No figure is published for these headphones, so none is added.
        Transport::Bluetooth if name == HEADPHONES => (RouteKind::HdbBluetooth, Link::Lossy, 0),
        Transport::Bluetooth => (RouteKind::Other, Link::Lossy, 0),
        // Digital ends at the Mac's own converter. What is plugged in can't be
        // seen: these headphones would digitise the signal again, and add 30 ms
        // by Sennheiser's figure.
        Transport::BuiltIn if is_jack(device) => (RouteKind::HeadphoneJack, Link::Lossless, 0),
        Transport::BuiltIn if is_speakers(device) => (RouteKind::Speakers, Link::Lossless, 0),
        _ => (RouteKind::Other, Link::Unknown, 0),
    };
    Route {
        kind,
        link,
        extra_latency_ms,
    }
}

fn is_jack(device: &DeviceInfo) -> bool {
    device.id.0 == JACK_UID || device.name == "External Headphones"
}

fn is_speakers(device: &DeviceInfo) -> bool {
    device.id.0 == SPEAKERS_UID || device.name.ends_with("Speakers")
}

/// Which device to prefer when more than one of these is connected: cable,
/// then dongle, then the Mac's own Bluetooth. None when none of them is.
pub fn preferred(devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    [
        RouteKind::HdbUsb,
        RouteKind::HdbDongle,
        RouteKind::HdbBluetooth,
    ]
    .into_iter()
    .find_map(|kind| devices.iter().find(|device| classify(device).kind == kind))
}

#[cfg(test)]
mod tests {
    use lyre_engine::DeviceId;
    use lyre_signal::DeviceFormat;

    use super::*;

    fn device(id: &str, name: &str, transport: Transport) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId(id.into()),
            name: name.into(),
            transport,
            formats: vec![DeviceFormat {
                sample_rate: 96_000,
                bits: 24,
            }],
        }
    }

    fn kind_and_link(name: &str, transport: Transport) -> (RouteKind, Link) {
        let route = classify(&device("uid", name, transport));
        (route.kind, route.link)
    }

    #[test]
    fn one_name_is_two_routes_with_different_claims() {
        assert_eq!(
            kind_and_link("HDB 630", Transport::Usb),
            (RouteKind::HdbUsb, Link::Lossless)
        );
        assert_eq!(
            kind_and_link("HDB 630", Transport::Bluetooth),
            (RouteKind::HdbBluetooth, Link::Lossy)
        );
    }

    #[test]
    fn the_dongle_is_lossy_even_at_96_khz_and_24_bits() {
        assert_eq!(
            kind_and_link("BTD 700", Transport::Usb),
            (RouteKind::HdbDongle, Link::Lossy)
        );
    }

    #[test]
    fn a_name_alone_or_a_similar_name_proves_nothing() {
        for (name, transport) in [
            ("HDB 630", Transport::Virtual),
            ("BTD 700", Transport::AirPlay),
            ("HDB 630 (2)", Transport::Usb),
            ("btd 700", Transport::Usb),
            ("External Headphones", Transport::Usb),
            ("Studio Speakers", Transport::Usb),
        ] {
            assert_eq!(
                kind_and_link(name, transport),
                (RouteKind::Other, Link::Unknown),
                "{name} on {transport:?}"
            );
        }
    }

    #[test]
    fn every_bluetooth_device_is_lossy() {
        for name in ["BTD 700", "Someone's headphones"] {
            assert_eq!(
                kind_and_link(name, Transport::Bluetooth),
                (RouteKind::Other, Link::Lossy)
            );
        }
    }

    #[test]
    fn built_in_outputs_are_told_apart_in_any_language() {
        let jack = device(JACK_UID, "Externe Kopfhörer", Transport::BuiltIn);
        assert_eq!(classify(&jack).kind, RouteKind::HeadphoneJack);
        let speakers = device(SPEAKERS_UID, "MacBook Pro-Lautsprecher", Transport::BuiltIn);
        assert_eq!(classify(&speakers).kind, RouteKind::Speakers);
    }

    #[test]
    fn only_hops_the_system_cannot_see_add_delay() {
        let delay = |name, transport| classify(&device("uid", name, transport)).extra_latency_ms;
        assert!(delay("BTD 700", Transport::Usb) > delay("HDB 630", Transport::Usb));
        assert_eq!(delay("External Headphones", Transport::BuiltIn), 0);
        assert_eq!(delay("Some DAC", Transport::Usb), 0);
    }

    #[test]
    fn prefers_cable_then_dongle_then_bluetooth() {
        let speakers = device(SPEAKERS_UID, "MacBook Pro Speakers", Transport::BuiltIn);
        let bluetooth = device("bt", "HDB 630", Transport::Bluetooth);
        let dongle = device("dongle", "BTD 700", Transport::Usb);
        let cable = device("cable", "HDB 630", Transport::Usb);

        let mut connected = vec![speakers];
        assert_eq!(preferred(&connected), None);
        for better in [bluetooth, dongle, cable] {
            connected.push(better.clone());
            assert_eq!(preferred(&connected), Some(&better));
        }
        connected.reverse();
        assert_eq!(
            preferred(&connected).map(|d| d.id.0.as_str()),
            Some("cable")
        );
    }
}
