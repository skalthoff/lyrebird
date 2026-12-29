//! Puts a device into a format, and puts it back.
//!
//! Setting a format only asks for it: the call returns before the device has
//! switched, and macOS 26 is known to leave some USB devices behind. So every
//! change waits until the device itself reports it.

use std::time::{Duration, Instant};

use lyre_engine::DeviceError;
use lyre_signal::DeviceFormat;

use super::formats::{self, RangedFormat, StreamFormat, same_rate};

/// The longest to go without looking, in case a notification is lost.
const RECHECK: Duration = Duration::from_millis(100);

/// What the device reports about itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Current {
    pub nominal_rate: f64,
    pub physical: StreamFormat,
}

impl Current {
    pub fn is(&self, format: &StreamFormat) -> bool {
        same_rate(self.nominal_rate, format.sample_rate) && self.physical.matches(format)
    }
}

/// The device's settings, one call each. Core Audio on a Mac, a pretend device
/// in tests.
pub(crate) trait Controls {
    fn available(&self) -> Result<Vec<RangedFormat>, DeviceError>;
    fn current(&self) -> Result<Current, DeviceError>;
    fn set_nominal_rate(&self, rate: f64) -> Result<(), DeviceError>;
    fn set_physical(&self, format: &StreamFormat) -> Result<(), DeviceError>;
    /// The process with exclusive use of the device.
    fn owner(&self) -> Result<Option<i32>, DeviceError>;
    /// Takes exclusive use when nobody has it, and gives it up when this
    /// process does. The system ignores which of the two was meant.
    fn toggle_owner(&self) -> Result<(), DeviceError>;
    fn own_process(&self) -> i32;
    /// Returns when a setting has changed, or after `limit`.
    fn wait(&self, limit: Duration);
}

/// A device held in a chosen format. Dropping it undoes everything.
pub(crate) struct Switched<C: Controls> {
    controls: C,
    format: StreamFormat,
    original: Current,
    /// This process already had exclusive use, through another stream that is
    /// the one to release it.
    owned_before: bool,
    /// The device confirmed `format`.
    confirmed: bool,
    patience: Duration,
}

impl<C: Controls> Switched<C> {
    /// `patience` is how long to wait for the device to confirm one change.
    pub fn new(
        controls: C,
        wanted: DeviceFormat,
        exclusive: bool,
        patience: Duration,
    ) -> Result<Self, DeviceError> {
        let refused = || DeviceError::FormatRefused(wanted.sample_rate, wanted.bits);
        let owner = controls.owner()?;
        let owned_before = owner == Some(controls.own_process());
        if owner.is_some() && !owned_before {
            return Err(DeviceError::Busy);
        }
        let format = formats::pick(&controls.available()?, wanted).ok_or_else(refused)?;
        let original = controls.current()?;

        // From here on, an early return drops this and so undoes what was done.
        let mut switched = Self {
            controls,
            format,
            original,
            owned_before,
            confirmed: false,
            patience,
        };
        if exclusive && !owned_before {
            switched.take_ownership()?;
        }
        if !switched.apply(&format)? {
            // The device may only be slow. Asking for the old format once more
            // keeps the change from arriving after this has given up on it.
            let _ = switched.controls.set_physical(&original.physical);
            return Err(refused());
        }
        switched.confirmed = true;
        Ok(switched)
    }

    pub fn format(&self) -> &StreamFormat {
        &self.format
    }

    fn take_ownership(&self) -> Result<(), DeviceError> {
        self.controls.toggle_owner()?;
        // Another process may have been quicker, and then nothing changed.
        if self.controls.owner()? == Some(self.controls.own_process()) {
            Ok(())
        } else {
            Err(DeviceError::Busy)
        }
    }

    /// False when the device never reported `format`.
    fn apply(&self, format: &StreamFormat) -> Result<bool, DeviceError> {
        let rate = format.sample_rate;
        if !same_rate(self.controls.current()?.nominal_rate, rate) {
            // A refusal here isn't final. The physical format carries the rate
            // too, and some devices offer the rate only at another depth.
            match self.controls.set_nominal_rate(rate) {
                Ok(()) => {
                    self.wait_for(|current| same_rate(current.nominal_rate, rate))?;
                }
                Err(DeviceError::Gone) => return Err(DeviceError::Gone),
                Err(_) => {}
            }
        }
        if !self.controls.current()?.physical.matches(format) {
            match self.controls.set_physical(format) {
                Ok(()) => {}
                Err(DeviceError::Gone) => return Err(DeviceError::Gone),
                Err(_) => return Ok(false),
            }
        }
        self.wait_for(|current| current.is(format))
    }

    fn wait_for(&self, done: impl Fn(&Current) -> bool) -> Result<bool, DeviceError> {
        let start = Instant::now();
        loop {
            if done(&self.controls.current()?) {
                return Ok(true);
            }
            let Some(left) = self
                .patience
                .checked_sub(start.elapsed())
                .filter(|left| !left.is_zero())
            else {
                return Ok(false);
            };
            self.controls.wait(left.min(RECHECK));
        }
    }

    fn restore(&self) -> Result<bool, DeviceError> {
        let current = self.controls.current()?;
        // Whoever changed the format since then meant to, so it stays.
        if self.confirmed && !current.is(&self.format) {
            return Ok(true);
        }
        let original = &self.original;
        let untouched = same_rate(current.nominal_rate, original.nominal_rate)
            && current.physical.matches(&original.physical);
        Ok(untouched || self.apply(&original.physical)?)
    }

    fn release_ownership(&self) -> Result<(), DeviceError> {
        // The system also takes exclusive use on its own for some formats, so
        // this asks who has it instead of remembering.
        if !self.owned_before && self.controls.owner()? == Some(self.controls.own_process()) {
            self.controls.toggle_owner()?;
        }
        Ok(())
    }
}

impl<C: Controls> Drop for Switched<C> {
    fn drop(&mut self) {
        match self.restore() {
            Ok(true) | Err(DeviceError::Gone) => {}
            Ok(false) => tracing::warn!("the output device did not return to its earlier format"),
            Err(error) => tracing::warn!(%error, "could not restore the output device's format"),
        }
        match self.release_ownership() {
            Ok(()) | Err(DeviceError::Gone) => {}
            Err(error) => tracing::warn!(%error, "could not give up exclusive use of the device"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use lyre_engine::sim;

    use super::super::formats::tests::{fixed, pcm};
    use super::*;

    const ME: i32 = 100;
    const SOMEONE_ELSE: i32 = 200;

    /// Offers the headphones' formats, starts at 48 kHz and 24 bits, and
    /// changes only after `delay` waits, as real devices do.
    struct Device {
        current: Cell<Current>,
        coming: RefCell<Option<(u32, Current)>>,
        delay: u32,
        /// Accepts a change to this depth and then does nothing.
        ignores_bits: Option<u32>,
        ignores_everything: bool,
        /// Refuses a rate that isn't offered at the current depth.
        strict_rates: bool,
        gone: Cell<bool>,
        owner: Cell<Option<i32>>,
        rival: bool,
        toggles: Cell<u32>,
        writes: Cell<u32>,
    }

    impl Device {
        fn new() -> Self {
            Self {
                current: Cell::new(at(48_000, 24)),
                coming: RefCell::new(None),
                delay: 2,
                ignores_bits: None,
                ignores_everything: false,
                strict_rates: false,
                gone: Cell::new(false),
                owner: Cell::new(None),
                rival: false,
                toggles: Cell::new(0),
                writes: Cell::new(0),
            }
        }

        fn change_to(&self, next: Current) {
            self.writes.set(self.writes.get() + 1);
            if !self.ignores_everything {
                *self.coming.borrow_mut() = Some((self.delay, next));
            }
        }

        fn is_at(&self, sample_rate: u32, bits: u32) -> bool {
            self.coming.borrow().is_none() && self.current.get() == at(sample_rate, bits)
        }
    }

    fn at(sample_rate: u32, bits: u32) -> Current {
        Current {
            nominal_rate: f64::from(sample_rate),
            physical: pcm(sample_rate, bits, 2),
        }
    }

    impl Controls for &Device {
        fn available(&self) -> Result<Vec<RangedFormat>, DeviceError> {
            Ok(sim::HDB_630_USB
                .iter()
                .map(|format| fixed(pcm(format.sample_rate, format.bits.into(), 2)))
                .collect())
        }

        fn current(&self) -> Result<Current, DeviceError> {
            if self.gone.get() {
                return Err(DeviceError::Gone);
            }
            Ok(self.current.get())
        }

        fn set_nominal_rate(&self, rate: f64) -> Result<(), DeviceError> {
            let depths: Vec<u32> = sim::HDB_630_USB
                .iter()
                .filter(|format| f64::from(format.sample_rate) == rate)
                .map(|format| format.bits.into())
                .collect();
            let bits = self.current.get().physical.bits;
            if self.strict_rates && !depths.contains(&bits) {
                return Err(DeviceError::Other("not at this depth".into()));
            }
            let bits = if depths.contains(&bits) {
                bits
            } else {
                depths[0]
            };
            self.change_to(at(rate as u32, bits));
            Ok(())
        }

        fn set_physical(&self, format: &StreamFormat) -> Result<(), DeviceError> {
            if self.ignores_bits != Some(format.bits) {
                self.change_to(at(format.sample_rate as u32, format.bits));
            }
            Ok(())
        }

        fn owner(&self) -> Result<Option<i32>, DeviceError> {
            Ok(self.owner.get())
        }

        fn toggle_owner(&self) -> Result<(), DeviceError> {
            self.toggles.set(self.toggles.get() + 1);
            if self.rival {
                self.owner.set(Some(SOMEONE_ELSE));
            }
            match self.owner.get() {
                None => self.owner.set(Some(ME)),
                Some(ME) => self.owner.set(None),
                Some(_) => {}
            }
            Ok(())
        }

        fn own_process(&self) -> i32 {
            ME
        }

        fn wait(&self, _limit: Duration) {
            std::thread::sleep(Duration::from_millis(1));
            let mut coming = self.coming.borrow_mut();
            match coming.as_mut() {
                Some((0, next)) => {
                    self.current.set(*next);
                    *coming = None;
                }
                Some((left, _)) => *left -= 1,
                None => {}
            }
        }
    }

    fn open(
        device: &Device,
        sample_rate: u32,
        bits: u8,
        exclusive: bool,
    ) -> Result<Switched<&Device>, DeviceError> {
        let wanted = DeviceFormat { sample_rate, bits };
        Switched::new(device, wanted, exclusive, Duration::from_millis(40))
    }

    #[test]
    fn holds_the_format_until_dropped() {
        for (sample_rate, bits) in [(44_100, 16), (48_000, 16), (96_000, 24)] {
            let device = Device::new();
            let held = open(&device, sample_rate, bits, false).expect("a listed format");
            assert!(device.is_at(sample_rate, bits.into()));
            assert_eq!(*held.format(), pcm(sample_rate, bits.into(), 2));
            drop(held);
            assert!(device.is_at(48_000, 24));
        }
    }

    #[test]
    fn a_device_already_in_the_format_is_not_touched() {
        let device = Device::new();
        drop(open(&device, 48_000, 24, false).expect("already there"));
        assert_eq!(device.writes.get(), 0);
    }

    #[test]
    fn a_device_that_never_switches_is_an_error() {
        let device = Device {
            ignores_everything: true,
            ..Device::new()
        };
        assert_eq!(
            open(&device, 96_000, 24, true).err(),
            Some(DeviceError::FormatRefused(96_000, 24))
        );
        assert!(device.is_at(48_000, 24));
        assert_eq!(device.owner.get(), None);
    }

    #[test]
    fn a_switch_that_comes_too_late_is_called_off() {
        let device = Device {
            delay: 1_000,
            ..Device::new()
        };
        assert_eq!(
            open(&device, 96_000, 24, false).err(),
            Some(DeviceError::FormatRefused(96_000, 24))
        );
        let coming = device.coming.borrow().map(|(_, next)| next);
        assert_eq!(coming, Some(at(48_000, 24)));
    }

    #[test]
    fn half_a_switch_is_undone() {
        let device = Device {
            ignores_bits: Some(16),
            current: Cell::new(at(96_000, 24)),
            ..Device::new()
        };
        assert_eq!(
            open(&device, 48_000, 16, false).err(),
            Some(DeviceError::FormatRefused(48_000, 16))
        );
        assert!(device.is_at(96_000, 24));
    }

    #[test]
    fn the_physical_format_carries_a_rate_refused_on_its_own() {
        let device = Device {
            strict_rates: true,
            ..Device::new()
        };
        let held = open(&device, 44_100, 16, false).expect("the depth changes with it");
        assert!(device.is_at(44_100, 16));
        drop(held);
        assert!(device.is_at(48_000, 24));
    }

    #[test]
    fn a_format_the_device_does_not_list_is_refused_untouched() {
        let device = Device::new();
        assert_eq!(
            open(&device, 44_100, 24, true).err(),
            Some(DeviceError::FormatRefused(44_100, 24))
        );
        assert_eq!((device.writes.get(), device.toggles.get()), (0, 0));
    }

    #[test]
    fn exclusive_use_is_taken_once_and_given_back_once() {
        let device = Device::new();
        let held = open(&device, 96_000, 24, true).expect("nobody owns it");
        assert_eq!((device.owner.get(), device.toggles.get()), (Some(ME), 1));
        drop(held);
        assert_eq!((device.owner.get(), device.toggles.get()), (None, 2));
    }

    #[test]
    fn a_shared_stream_never_toggles_ownership() {
        let device = Device::new();
        drop(open(&device, 96_000, 24, false).expect("nobody owns it"));
        assert_eq!(device.toggles.get(), 0);
    }

    #[test]
    fn ownership_held_by_an_earlier_stream_stays_with_it() {
        let device = Device {
            owner: Cell::new(Some(ME)),
            ..Device::new()
        };
        drop(open(&device, 96_000, 24, true).expect("already ours"));
        assert_eq!((device.owner.get(), device.toggles.get()), (Some(ME), 0));
    }

    #[test]
    fn ownership_the_system_took_for_us_is_given_back() {
        let device = Device::new();
        let held = open(&device, 96_000, 24, false).expect("nobody owns it");
        device.owner.set(Some(ME));
        drop(held);
        assert_eq!(device.owner.get(), None);
    }

    #[test]
    fn someone_elses_device_is_busy_and_left_alone() {
        let device = Device {
            owner: Cell::new(Some(SOMEONE_ELSE)),
            ..Device::new()
        };
        for exclusive in [true, false] {
            let result = open(&device, 96_000, 24, exclusive);
            assert_eq!(result.err(), Some(DeviceError::Busy));
        }
        assert_eq!((device.writes.get(), device.toggles.get()), (0, 0));
    }

    #[test]
    fn losing_the_race_for_ownership_is_busy() {
        let device = Device {
            rival: true,
            ..Device::new()
        };
        let result = open(&device, 96_000, 24, true);
        assert_eq!(result.err(), Some(DeviceError::Busy));
        assert_eq!(device.owner.get(), Some(SOMEONE_ELSE));
        assert_eq!(device.toggles.get(), 1);
    }

    #[test]
    fn a_change_made_by_someone_else_survives() {
        let device = Device::new();
        let held = open(&device, 96_000, 24, false).expect("a listed format");
        device.current.set(at(44_100, 16));
        drop(held);
        assert!(device.is_at(44_100, 16));
    }

    #[test]
    fn a_vanished_device_does_not_use_up_the_wait() {
        let device = Device::new();
        let held = open(&device, 96_000, 24, false).expect("a listed format");
        device.gone.set(true);
        drop(held);
        let start = Instant::now();
        assert_eq!(
            Switched::new(&device, sim::HDB_630_USB[0], false, Duration::from_secs(60)).err(),
            Some(DeviceError::Gone)
        );
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
