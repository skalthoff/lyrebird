//! Keeps the BTD 700's last report for whoever asks.

use std::sync::Arc;

use lyre_output::dongle::{self, Codec, Connection, LinkDepth, LinkRate};
use parking_lot::Mutex;

use crate::{DongleStatus, Listener};

pub struct Dongle {
    status: Arc<Mutex<Option<DongleStatus>>>,
    #[cfg(target_os = "macos")]
    _monitor: Option<lyre_output::coreaudio::hid::DongleMonitor>,
}

impl Dongle {
    #[cfg(target_os = "macos")]
    pub fn watch(listener: Arc<dyn Listener>) -> Self {
        let status = Arc::new(Mutex::new(None));
        let monitor = lyre_output::coreaudio::hid::DongleMonitor::start({
            let status = status.clone();
            move |news| {
                *status.lock() = news.map(Into::into);
                listener.on_event(crate::CoreEvent::Devices);
            }
        });
        let monitor = monitor
            .inspect_err(|error| tracing::info!(%error, "the dongle's status is not available"))
            .ok();
        Self {
            status,
            _monitor: monitor,
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn watch(_listener: Arc<dyn Listener>) -> Self {
        Self {
            status: Arc::default(),
        }
    }

    pub fn status(&self) -> Option<DongleStatus> {
        self.status.lock().clone()
    }
}

impl From<dongle::DongleStatus> for DongleStatus {
    fn from(status: dongle::DongleStatus) -> Self {
        Self {
            codec: status.codec.and_then(|codec| {
                Some(match codec {
                    Codec::None => return None,
                    Codec::Sbc => "SBC".to_owned(),
                    Codec::AptX => "aptX".to_owned(),
                    Codec::AptXAdaptive => "aptX Adaptive".to_owned(),
                    Codec::AptXLossless => "aptX Lossless".to_owned(),
                    Codec::AptXLite => "aptX Lite".to_owned(),
                    Codec::Lc3 => "LC3".to_owned(),
                    Codec::Unknown(bits) => format!("codec {bits:#06x}"),
                })
            }),
            sample_rate: status.link.and_then(|link| match link.rate {
                LinkRate::Hz(hz) => Some(hz),
                LinkRate::Unknown(_) => None,
            }),
            bits: status.link.and_then(|link| match link.depth {
                LinkDepth::Bits(bits) => Some(bits),
                LinkDepth::Unknown(_) => None,
            }),
            in_call: status.connection == Some(Connection::StreamingVoice),
        }
    }
}
