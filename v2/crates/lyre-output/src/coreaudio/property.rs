//! Typed access to the properties of Core Audio's objects.

use std::ffi::c_void;
use std::mem;
use std::ptr::{self, NonNull};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use lyre_engine::DeviceError;
use objc2_core_audio::{
    AudioObjectAddPropertyListenerBlock, AudioObjectGetPropertyData,
    AudioObjectGetPropertyDataSize, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertyScope, AudioObjectPropertySelector, AudioObjectRemovePropertyListenerBlock,
    AudioObjectSetPropertyData, AudioStreamRangedDescription, kAudioDevicePermissionsError,
    kAudioHardwareBadDeviceError, kAudioHardwareBadObjectError, kAudioHardwareBadStreamError,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput,
};
use objc2_core_audio_types::AudioStreamBasicDescription;
use objc2_core_foundation::{CFRetained, CFString};

/// Turns a Core Audio status into this crate's errors.
pub(super) fn check(status: i32) -> Result<(), DeviceError> {
    #[allow(non_upper_case_globals)]
    match status {
        0 => Ok(()),
        kAudioHardwareBadDeviceError
        | kAudioHardwareBadObjectError
        | kAudioHardwareBadStreamError => Err(DeviceError::Gone),
        kAudioDevicePermissionsError => Err(DeviceError::Busy),
        other => Err(DeviceError::Other(format!(
            "Core Audio refused with {}",
            readable(other)
        ))),
    }
}

/// Most statuses are four letters packed into a number.
fn readable(status: i32) -> String {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|byte| (b' '..=b'~').contains(byte)) {
        format!("'{}'", String::from_utf8_lossy(&bytes))
    } else {
        status.to_string()
    }
}

/// Values the system fills in as plain bytes.
///
/// # Safety
///
/// Every bit pattern must be a valid value, and the layout must be C's.
pub(super) unsafe trait Plain: Copy {}

// SAFETY: a number is valid whatever its bits are.
unsafe impl Plain for u32 {}
// SAFETY: as above.
unsafe impl Plain for i32 {}
// SAFETY: as above.
unsafe impl Plain for f64 {}
// SAFETY: a C struct made only of numbers.
unsafe impl Plain for AudioStreamBasicDescription {}
// SAFETY: as above.
unsafe impl Plain for AudioStreamRangedDescription {}

/// One property of one object.
#[derive(Clone, Copy)]
pub(super) struct Property {
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
}

impl Property {
    pub fn global(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Self {
        Self::new(object, selector, kAudioObjectPropertyScopeGlobal)
    }

    pub fn output(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Self {
        Self::new(object, selector, kAudioObjectPropertyScopeOutput)
    }

    pub fn input(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Self {
        Self::new(object, selector, kAudioObjectPropertyScopeInput)
    }

    fn new(
        object: AudioObjectID,
        selector: AudioObjectPropertySelector,
        scope: AudioObjectPropertyScope,
    ) -> Self {
        Self {
            object,
            address: AudioObjectPropertyAddress {
                mSelector: selector,
                mScope: scope,
                mElement: kAudioObjectPropertyElementMain,
            },
        }
    }

    fn address(&self) -> NonNull<AudioObjectPropertyAddress> {
        NonNull::from(&self.address)
    }

    pub fn get<T: Plain>(&self) -> Result<T, DeviceError> {
        // SAFETY: every bit pattern of a `Plain` type is valid, zeroes too.
        let mut value: T = unsafe { mem::zeroed() };
        // SAFETY: `value` has room for the stated size.
        unsafe { self.read(None, size_of::<T>(), NonNull::from(&mut value).cast())? };
        Ok(value)
    }

    pub fn list<T: Plain>(&self) -> Result<Vec<T>, DeviceError> {
        let mut size = 0_u32;
        // SAFETY: the address and the size outlive the call, and this property
        // takes no qualifier.
        check(unsafe {
            AudioObjectGetPropertyDataSize(
                self.object,
                self.address(),
                0,
                ptr::null(),
                NonNull::from(&mut size),
            )
        })?;
        // SAFETY: every bit pattern of a `Plain` type is valid, zeroes too.
        let mut values = vec![unsafe { mem::zeroed::<T>() }; size as usize / size_of::<T>()];
        if values.is_empty() {
            return Ok(values);
        }
        let room = size_of_val(values.as_slice());
        let into = NonNull::from(values.as_mut_slice()).cast();
        // SAFETY: `values` has room for the stated size.
        let filled = unsafe { self.read(None, room, into)? };
        // The list may have become shorter since its size was read.
        values.truncate(filled / size_of::<T>());
        Ok(values)
    }

    pub fn set<T: Plain>(&self, value: &T) -> Result<(), DeviceError> {
        // SAFETY: `value` is readable for its own size.
        unsafe { self.write(size_of::<T>(), NonNull::from(value).cast()) }
    }

    pub fn string(&self) -> Result<String, DeviceError> {
        let mut string: *mut CFString = ptr::null_mut();
        // SAFETY: this property's value is one string reference, and `string`
        // has room for it.
        unsafe {
            self.read(
                None,
                size_of::<*mut CFString>(),
                NonNull::from(&mut string).cast(),
            )?
        };
        let string = NonNull::new(string)
            .ok_or_else(|| DeviceError::Other("Core Audio returned no text".into()))?;
        // SAFETY: the system hands over a reference that the caller releases.
        Ok(unsafe { CFRetained::from_raw(string) }.to_string())
    }

    /// Looks up an object by name, for the properties that take one.
    pub fn look_up(&self, name: &str) -> Result<AudioObjectID, DeviceError> {
        let name = CFString::from_str(name);
        let mut found: AudioObjectID = 0;
        // SAFETY: the value is one object id, and `found` has room for it.
        unsafe {
            self.read(
                Some(&name),
                size_of::<AudioObjectID>(),
                NonNull::from(&mut found).cast(),
            )?
        };
        Ok(found)
    }

    /// Returns the number of bytes written.
    ///
    /// # Safety
    ///
    /// `into` must be writable for `size` bytes, and suit the property's type.
    pub unsafe fn read(
        &self,
        qualifier: Option<&CFString>,
        size: usize,
        into: NonNull<c_void>,
    ) -> Result<usize, DeviceError> {
        let mut size = size as u32;
        let qualifier = qualifier.map(ptr::from_ref);
        let (qualifier_size, qualifier) = match &qualifier {
            Some(string) => (
                size_of::<*const CFString>() as u32,
                ptr::from_ref(string).cast(),
            ),
            None => (0, ptr::null()),
        };
        // SAFETY: the address, qualifier and size live until the call returns,
        // and the caller promises that `into` holds `size` bytes.
        check(unsafe {
            AudioObjectGetPropertyData(
                self.object,
                self.address(),
                qualifier_size,
                qualifier,
                NonNull::from(&mut size),
                into,
            )
        })?;
        Ok(size as usize)
    }

    /// # Safety
    ///
    /// `from` must be readable for `size` bytes, and suit the property's type.
    pub unsafe fn write(&self, size: usize, from: NonNull<c_void>) -> Result<(), DeviceError> {
        // SAFETY: the caller promises that `from` holds `size` bytes. The system
        // only reads them.
        check(unsafe {
            AudioObjectSetPropertyData(
                self.object,
                self.address(),
                0,
                ptr::null(),
                size as u32,
                from,
            )
        })
    }

    /// Runs `on_change` on `queue` after each change, until the listener is
    /// dropped. A change already on its way may still arrive after that.
    pub fn listen(
        &self,
        queue: &DispatchRetained<DispatchQueue>,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Result<Listener, DeviceError> {
        let block = RcBlock::new(move |_count: u32, _: NonNull<AudioObjectPropertyAddress>| {
            on_change();
        });
        // SAFETY: the address outlives the call. The system keeps its own
        // references to the block and the queue, and the closure may run on
        // any thread because it is Send and Sync.
        check(unsafe {
            AudioObjectAddPropertyListenerBlock(
                self.object,
                self.address(),
                Some(queue),
                RcBlock::as_ptr(&block),
            )
        })?;
        Ok(Listener {
            property: *self,
            queue: queue.clone(),
            block,
        })
    }
}

/// Stops listening when dropped.
///
/// It uses a dispatch queue because Apple documents that listeners with one
/// never run on the audio thread, save for two properties not used here.
pub(super) struct Listener {
    property: Property,
    queue: DispatchRetained<DispatchQueue>,
    block: RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>,
}

// SAFETY: a block's reference count is atomic, and `listen` only accepts
// closures that are Send and Sync, so any thread may hold or drop it.
unsafe impl Send for Listener {}
// SAFETY: as above, and a shared `Listener` offers nothing to call.
unsafe impl Sync for Listener {}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the same address, queue and block that were registered. An
        // error means the object is gone and its listeners with it.
        unsafe {
            AudioObjectRemovePropertyListenerBlock(
                self.property.object,
                self.property.address(),
                Some(&self.queue),
                RcBlock::as_ptr(&self.block),
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use objc2_core_audio::{
        kAudioHardwarePropertyDevices, kAudioHardwarePropertyTranslateUIDToDevice,
        kAudioObjectSystemObject,
    };

    use super::*;

    #[test]
    fn statuses_become_the_errors_the_engine_acts_on() {
        assert_eq!(check(0), Ok(()));
        assert_eq!(check(i32::from_be_bytes(*b"!dev")), Err(DeviceError::Gone));
        assert_eq!(check(i32::from_be_bytes(*b"!obj")), Err(DeviceError::Gone));
        assert_eq!(check(i32::from_be_bytes(*b"!hog")), Err(DeviceError::Busy));
        let Err(DeviceError::Other(message)) = check(i32::from_be_bytes(*b"nope")) else {
            panic!("an unnamed status is still an error");
        };
        assert!(message.contains("'nope'"), "{message}");
    }

    #[test]
    fn the_system_object_answers() {
        let system = kAudioObjectSystemObject as AudioObjectID;
        Property::global(system, kAudioHardwarePropertyDevices)
            .list::<AudioObjectID>()
            .expect("the system always has a device list, even an empty one");
        let found = Property::global(system, kAudioHardwarePropertyTranslateUIDToDevice)
            .look_up("no such device")
            .expect("an unknown name is not an error");
        assert_eq!(found, 0);
    }
}
