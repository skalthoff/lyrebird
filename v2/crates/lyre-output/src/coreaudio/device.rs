//! One output device: its description, its settings, and the stream that plays
//! through it.

use std::ffi::c_void;
use std::mem::offset_of;
use std::process;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchRetained};
use lyre_engine::{DeviceError, DeviceEvent, DeviceId, DeviceInfo, OutputStream, Transport};
use lyre_signal::DeviceFormat;
use objc2_core_audio::*;
use objc2_core_audio_types::AudioStreamBasicDescription;
use parking_lot::{Condvar, Mutex};

use super::Events;
use super::formats::{self, RangedFormat, StreamFormat};
use super::io::{Io, Render, io_proc};
use super::property::{Listener, Property, check};
use super::switch::{Controls, Current, Switched};

/// How long a device gets to confirm each change.
const PATIENCE: Duration = Duration::from_secs(2);

/// Far more than one callback takes.
const CALLBACK_PATIENCE: Duration = Duration::from_secs(1);

pub(super) const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

impl From<AudioStreamBasicDescription> for StreamFormat {
    fn from(format: AudioStreamBasicDescription) -> Self {
        Self {
            sample_rate: format.mSampleRate,
            id: format.mFormatID,
            flags: format.mFormatFlags,
            bytes_per_packet: format.mBytesPerPacket,
            frames_per_packet: format.mFramesPerPacket,
            bytes_per_frame: format.mBytesPerFrame,
            channels: format.mChannelsPerFrame,
            bits: format.mBitsPerChannel,
        }
    }
}

impl From<&StreamFormat> for AudioStreamBasicDescription {
    fn from(format: &StreamFormat) -> Self {
        Self {
            mSampleRate: format.sample_rate,
            mFormatID: format.id,
            mFormatFlags: format.flags,
            mBytesPerPacket: format.bytes_per_packet,
            mFramesPerPacket: format.frames_per_packet,
            mBytesPerFrame: format.bytes_per_frame,
            mChannelsPerFrame: format.channels,
            mBitsPerChannel: format.bits,
            mReserved: 0,
        }
    }
}

/// None for a device that has no output, or that was just unplugged and is
/// still listed.
pub(super) fn describe(device: AudioObjectID) -> Result<Option<DeviceInfo>, DeviceError> {
    if Property::global(device, kAudioDevicePropertyDeviceIsAlive).get::<u32>()? == 0 {
        return Ok(None);
    }
    let Some(stream) = output_stream(device)? else {
        return Ok(None);
    };
    Ok(Some(DeviceInfo {
        id: id_of(device)?,
        name: Property::global(device, kAudioObjectPropertyName).string()?,
        transport: transport(
            Property::global(device, kAudioDevicePropertyTransportType).get::<u32>()?,
        ),
        formats: formats::stereo_formats(&available(stream)?),
    }))
}

pub(super) fn id_of(device: AudioObjectID) -> Result<DeviceId, DeviceError> {
    Property::global(device, kAudioDevicePropertyDeviceUID)
        .string()
        .map(DeviceId)
}

fn transport(code: u32) -> Transport {
    #[allow(non_upper_case_globals)]
    match code {
        kAudioDeviceTransportTypeBuiltIn => Transport::BuiltIn,
        kAudioDeviceTransportTypeUSB => Transport::Usb,
        kAudioDeviceTransportTypeBluetooth | kAudioDeviceTransportTypeBluetoothLE => {
            Transport::Bluetooth
        }
        kAudioDeviceTransportTypeAirPlay => Transport::AirPlay,
        kAudioDeviceTransportTypeVirtual | kAudioDeviceTransportTypeAggregate => Transport::Virtual,
        _ => Transport::Other,
    }
}

/// The first output stream, which carries the device's first two channels.
fn output_stream(device: AudioObjectID) -> Result<Option<AudioObjectID>, DeviceError> {
    let streams = Property::output(device, kAudioDevicePropertyStreams).list::<AudioObjectID>()?;
    Ok(streams.first().copied())
}

fn available(stream: AudioObjectID) -> Result<Vec<RangedFormat>, DeviceError> {
    let formats = Property::global(stream, kAudioStreamPropertyAvailablePhysicalFormats)
        .list::<AudioStreamRangedDescription>()?;
    Ok(formats
        .into_iter()
        .map(|entry| RangedFormat {
            format: entry.mFormat.into(),
            min_rate: entry.mSampleRateRange.mMinimum,
            max_rate: entry.mSampleRateRange.mMaximum,
        })
        .collect())
}

fn physical_format(stream: AudioObjectID) -> Result<StreamFormat, DeviceError> {
    // Asked of the stream, not of the device: a headset's device also has a
    // microphone stream, and the question would be ambiguous.
    Property::global(stream, kAudioStreamPropertyPhysicalFormat)
        .get::<AudioStreamBasicDescription>()
        .map(StreamFormat::from)
}

fn current(device: AudioObjectID, stream: AudioObjectID) -> Result<Current, DeviceError> {
    Ok(Current {
        nominal_rate: Property::global(device, kAudioDevicePropertyNominalSampleRate).get()?,
        physical: physical_format(stream)?,
    })
}

/// Remembers a notification that arrives before anyone waits for it.
#[derive(Default)]
struct Signal {
    raised: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    fn raise(&self) {
        *self.raised.lock() = true;
        self.changed.notify_all();
    }

    fn wait(&self, limit: Duration) {
        let mut raised = self.raised.lock();
        if !*raised {
            self.changed.wait_for(&mut raised, limit);
        }
        *raised = false;
    }
}

struct DeviceControls {
    device: AudioObjectID,
    stream: AudioObjectID,
    signal: Arc<Signal>,
    _listeners: [Listener; 2],
}

impl DeviceControls {
    fn new(
        device: AudioObjectID,
        stream: AudioObjectID,
        queue: &DispatchRetained<DispatchQueue>,
    ) -> Result<Self, DeviceError> {
        let signal = Arc::new(Signal::default());
        let raise = || {
            let signal = Arc::clone(&signal);
            move || signal.raise()
        };
        let listeners = [
            Property::global(device, kAudioDevicePropertyNominalSampleRate)
                .listen(queue, raise())?,
            Property::global(stream, kAudioStreamPropertyPhysicalFormat).listen(queue, raise())?,
        ];
        Ok(Self {
            device,
            stream,
            signal,
            _listeners: listeners,
        })
    }

    fn hog_mode(&self) -> Property {
        Property::global(self.device, kAudioDevicePropertyHogMode)
    }
}

impl Controls for DeviceControls {
    fn available(&self) -> Result<Vec<RangedFormat>, DeviceError> {
        available(self.stream)
    }

    fn current(&self) -> Result<Current, DeviceError> {
        current(self.device, self.stream)
    }

    fn set_nominal_rate(&self, rate: f64) -> Result<(), DeviceError> {
        Property::global(self.device, kAudioDevicePropertyNominalSampleRate).set(&rate)
    }

    fn set_physical(&self, format: &StreamFormat) -> Result<(), DeviceError> {
        Property::global(self.stream, kAudioStreamPropertyPhysicalFormat)
            .set(&AudioStreamBasicDescription::from(format))
    }

    fn owner(&self) -> Result<Option<i32>, DeviceError> {
        let pid = self.hog_mode().get::<i32>()?;
        Ok((pid != -1).then_some(pid))
    }

    fn toggle_owner(&self) -> Result<(), DeviceError> {
        self.hog_mode().set(&self.own_process())
    }

    fn own_process(&self) -> i32 {
        process::id() as i32
    }

    fn wait(&self, limit: Duration) {
        self.signal.wait(limit);
    }
}

/// An IOProc on one device. Dropping it stops the callback, then puts the
/// device's format and ownership back.
pub(super) struct Stream<R: Render + 'static> {
    device: AudioObjectID,
    stream: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    /// Owned here, and shared with the callback through its client data.
    io: NonNull<Io<R>>,
    running: bool,
    /// Set when the stream is on its way out, so that its own changes to the
    /// device are not announced as someone else's.
    closing: Arc<AtomicBool>,
    listeners: Vec<Listener>,
    // Last, so that the format is restored once nothing plays.
    switched: Switched<DeviceControls>,
}

// SAFETY: `io` points to an `Io<R>` that is Send and Sync, because `R` is Send.
// The other parts are ids and handles that Core Audio accepts from any thread.
unsafe impl<R: Render> Send for Stream<R> {}

impl<R: Render + 'static> Stream<R> {
    pub fn open(
        id: &DeviceId,
        format: DeviceFormat,
        exclusive: bool,
        renderer: R,
        events: &Arc<Events>,
    ) -> Result<Self, DeviceError> {
        let device =
            Property::global(SYSTEM, kAudioHardwarePropertyTranslateUIDToDevice).look_up(&id.0)?;
        if device == kAudioObjectUnknown {
            return Err(DeviceError::Gone);
        }
        let stream = output_stream(device)?.ok_or(DeviceError::Gone)?;

        // A queue of its own, so that a slow event callback can't hold up the
        // notifications that confirm a switch.
        let queue = DispatchQueue::new("lyrebird.output.stream", None);
        let controls = DeviceControls::new(device, stream, &queue)?;
        let switched = Switched::new(controls, format, exclusive, PATIENCE)?;

        let virtual_format = Property::global(stream, kAudioStreamPropertyVirtualFormat)
            .get::<AudioStreamBasicDescription>()
            .map(StreamFormat::from)?;
        if !virtual_format.is_native_float() {
            return Err(DeviceError::Other(
                "the output device does not take 32-bit float samples".into(),
            ));
        }

        let io = NonNull::from(Box::leak(Box::new(Io::new(renderer))));
        let mut proc_id: AudioDeviceIOProcID = None;
        // SAFETY: `io_proc::<R>` expects an `Io<R>`, which `io` is. It is freed
        // only after the system has dropped the proc, in `drop`.
        let created = check(unsafe {
            AudioDeviceCreateIOProcID(
                device,
                Some(io_proc::<R>),
                io.as_ptr().cast(),
                NonNull::from(&mut proc_id),
            )
        });
        if let Err(error) = created {
            // SAFETY: no proc was created, so `io` was never shared.
            drop(unsafe { Box::from_raw(io.as_ptr()) });
            return Err(error);
        }

        // From here on, an early return drops this and so undoes everything.
        let mut opened = Self {
            device,
            stream,
            proc_id,
            io,
            running: false,
            closing: Arc::new(AtomicBool::new(false)),
            listeners: Vec::new(),
            switched,
        };
        switch_off_inputs(device, proc_id)?;
        opened.watch(id, events, &queue)?;
        Ok(opened)
    }

    fn watch(
        &mut self,
        id: &DeviceId,
        events: &Arc<Events>,
        queue: &DispatchRetained<DispatchQueue>,
    ) -> Result<(), DeviceError> {
        let (device, stream) = (self.device, self.stream);
        let expected = *self.switched.format();

        let announce = |event: DeviceEvent, happened: Box<dyn Fn() -> bool + Send + Sync>| {
            let events = Arc::clone(events);
            let closing = Arc::clone(&self.closing);
            let announced = AtomicBool::new(false);
            move || {
                if !closing.load(Ordering::Acquire)
                    && happened()
                    && !announced.swap(true, Ordering::AcqRel)
                {
                    events.send(&event);
                }
            }
        };

        let alive = Property::global(device, kAudioDevicePropertyDeviceIsAlive);
        let lost = announce(
            DeviceEvent::Lost(id.clone()),
            Box::new(move || !matches!(alive.get::<u32>(), Ok(1))),
        );
        // This stream's own switch may still be announced late, so a
        // notification counts only if the device is really in another format.
        let format_changed = Arc::new(announce(
            DeviceEvent::FormatChanged(id.clone()),
            Box::new(move || current(device, stream).is_ok_and(|now| !now.is(&expected))),
        ));

        self.listeners.push(alive.listen(queue, lost)?);
        for property in [
            Property::global(device, kAudioDevicePropertyNominalSampleRate),
            Property::global(stream, kAudioStreamPropertyPhysicalFormat),
        ] {
            let format_changed = Arc::clone(&format_changed);
            self.listeners
                .push(property.listen(queue, move || format_changed())?);
        }
        Ok(())
    }

    fn io(&self) -> &Io<R> {
        // SAFETY: `io` is freed only in `drop`, and only ever shared.
        unsafe { self.io.as_ref() }
    }
}

/// A callback on a device that also has a microphone would open it: that asks
/// the user for permission, shows the recording light, and drops wireless
/// headphones to call quality.
fn switch_off_inputs(
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
) -> Result<(), DeviceError> {
    let inputs = Property::input(device, kAudioDevicePropertyStreams).list::<AudioObjectID>()?;
    if inputs.is_empty() {
        return Ok(());
    }
    let property = Property::input(device, kAudioDevicePropertyIOProcStreamUsage);
    let mut usage = StreamUsage::new(proc_id, inputs.len(), false);
    // SAFETY: `usage` is laid out as this property's struct, with one entry for
    // each input stream, and `size` covers exactly that.
    unsafe { property.write(usage.size, usage.as_ptr())? };

    let mut confirmed = StreamUsage::new(proc_id, inputs.len(), true);
    // SAFETY: as above.
    unsafe { property.read(None, confirmed.size, confirmed.as_ptr())? };
    if confirmed.any_on() {
        return Err(DeviceError::Other(
            "the device would not leave its microphone off".into(),
        ));
    }
    Ok(())
}

/// `AudioHardwareIOProcStreamUsage`, which ends in an array as long as the
/// device has streams.
struct StreamUsage {
    words: Vec<u64>,
    size: usize,
    streams: usize,
}

impl StreamUsage {
    const FLAGS: usize = offset_of!(AudioHardwareIOProcStreamUsage, mStreamIsOn);

    fn new(proc_id: AudioDeviceIOProcID, streams: usize, on: bool) -> Self {
        let size = Self::FLAGS + streams * size_of::<u32>();
        let mut usage = Self {
            words: vec![0; size.div_ceil(size_of::<u64>())],
            size,
            streams,
        };
        let head = usage
            .as_ptr()
            .cast::<AudioHardwareIOProcStreamUsage>()
            .as_ptr();
        // SAFETY: the allocation is aligned for a pointer and long enough for
        // the two fields and `streams` flags.
        unsafe {
            (&raw mut (*head).mIOProc)
                .cast::<AudioDeviceIOProcID>()
                .write(proc_id);
            (&raw mut (*head).mNumberStreams).write(streams as u32);
            for index in 0..streams {
                usage.flags().add(index).write(on.into());
            }
        }
        usage
    }

    fn as_ptr(&mut self) -> NonNull<c_void> {
        NonNull::from(self.words.as_mut_slice()).cast()
    }

    fn flags(&mut self) -> *mut u32 {
        self.as_ptr().as_ptr().wrapping_byte_add(Self::FLAGS).cast()
    }

    fn any_on(&mut self) -> bool {
        let flags = self.flags();
        // SAFETY: `new` made room for `streams` flags and wrote them all.
        (0..self.streams).any(|index| unsafe { flags.add(index).read() } != 0)
    }
}

impl<R: Render + 'static> OutputStream for Stream<R> {
    fn start(&mut self) -> Result<(), DeviceError> {
        if self.running {
            return Ok(());
        }
        self.io().open();
        // SAFETY: `proc_id` belongs to this device and is not destroyed yet.
        if let Err(error) = check(unsafe { AudioDeviceStart(self.device, self.proc_id) }) {
            self.io().close(CALLBACK_PATIENCE);
            return Err(error);
        }
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), DeviceError> {
        if self.running {
            self.running = false;
            // SAFETY: as in `start`.
            if let Err(error) = check(unsafe { AudioDeviceStop(self.device, self.proc_id) }) {
                // The gate below silences the callback all the same.
                tracing::debug!(%error, "the output device did not stop");
            }
        }
        if self.io().close(CALLBACK_PATIENCE) {
            Ok(())
        } else {
            Err(DeviceError::Other(
                "the output device's callback did not return".into(),
            ))
        }
    }

    fn latency_frames(&self) -> u32 {
        // Read each time, because it can change while a stream is open.
        [
            Property::output(self.device, kAudioDevicePropertyLatency),
            Property::output(self.device, kAudioDevicePropertySafetyOffset),
            Property::global(self.stream, kAudioStreamPropertyLatency),
            Property::global(self.device, kAudioDevicePropertyBufferFrameSize),
        ]
        .iter()
        .map(|property| property.get::<u32>().unwrap_or(0))
        .fold(0, u32::saturating_add)
    }
}

impl<R: Render + 'static> Drop for Stream<R> {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.listeners.clear();
        let stopped = self.stop();
        // SAFETY: `proc_id` belongs to this device and is destroyed only here.
        let destroyed = check(unsafe { AudioDeviceDestroyIOProcID(self.device, self.proc_id) });
        match (stopped, destroyed) {
            // SAFETY: the callback is out of the gate and the system has let go
            // of the proc, so nothing refers to `io` any more.
            (Ok(()), Ok(())) => drop(unsafe { Box::from_raw(self.io.as_ptr()) }),
            // Better to lose a few kilobytes than to free memory that the
            // system may still pass to the callback.
            (stopped, destroyed) => {
                tracing::debug!(
                    ?stopped,
                    ?destroyed,
                    "left an audio callback's memory in place"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::thread;
    use std::time::Instant;

    use lyre_engine::OutputBackend;

    use super::super::CoreAudio;
    use super::*;

    /// Plays silence and counts how much of it.
    struct Silence(Arc<AtomicUsize>);

    impl Render for Silence {
        fn render(&mut self, out: &mut [f32]) {
            out.fill(0.0);
            self.0.fetch_add(out.len() / 2, Ordering::SeqCst);
        }
    }

    /// The default device, unless this machine has none that plays stereo.
    fn default_device() -> Option<(AudioObjectID, DeviceInfo)> {
        let device = Property::global(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice)
            .get::<AudioObjectID>()
            .expect("the system always answers this");
        let info = (device != kAudioObjectUnknown)
            .then(|| describe(device).expect("the default device can be read"))
            .flatten()
            .filter(|info| !info.formats.is_empty());
        if info.is_none() {
            eprintln!("skipped: this machine has no stereo output device");
        }
        Some((device, info?))
    }

    fn state(device: AudioObjectID) -> (Current, i32) {
        let stream = output_stream(device)
            .expect("the device can be read")
            .expect("it has an output");
        let owner = Property::global(device, kAudioDevicePropertyHogMode)
            .get()
            .expect("every device says who owns it");
        (current(device, stream).expect("it has a format"), owner)
    }

    #[test]
    fn the_default_device_is_listed_under_the_same_id() {
        let Some((_, info)) = default_device() else {
            return;
        };
        let system = CoreAudio::new();
        let default = system.default_device().expect("the system answers");
        assert_eq!(default.as_ref(), Some(&info.id));
        assert!(system.devices().expect("a list").contains(&info));
    }

    #[test]
    fn a_missing_device_is_gone() {
        let missing = DeviceId("no such device".into());
        let format = DeviceFormat {
            sample_rate: 48_000,
            bits: 24,
        };
        let silence = Silence(Arc::default());
        let result = Stream::open(&missing, format, false, silence, &Arc::default());
        assert_eq!(result.err(), Some(DeviceError::Gone));
    }

    #[test]
    fn plays_until_stopped_and_leaves_the_device_alone() {
        let Some((device, info)) = default_device() else {
            return;
        };
        let before = state(device);
        let format = DeviceFormat {
            sample_rate: before.0.nominal_rate as u32,
            bits: before.0.physical.bits as u8,
        };
        if !info.formats.contains(&format) {
            eprintln!("skipped: {} is in a format that is never used", info.name);
            return;
        }
        let played = Arc::new(AtomicUsize::new(0));
        let silence = Silence(Arc::clone(&played));
        let mut stream = Stream::open(&info.id, format, false, silence, &Arc::default())
            .expect("the device is in this format already");
        thread::sleep(Duration::from_millis(50));
        assert_eq!(played.load(Ordering::SeqCst), 0, "not started yet");

        for _ in 0..2 {
            let start = Instant::now();
            let from = played.load(Ordering::SeqCst);
            stream.start().expect("it starts");
            while played.load(Ordering::SeqCst) == from {
                assert!(start.elapsed() < Duration::from_secs(5), "no callback came");
                thread::sleep(Duration::from_millis(5));
            }
            stream.stop().expect("it stops");
            let total = played.load(Ordering::SeqCst);
            thread::sleep(Duration::from_millis(100));
            assert_eq!(played.load(Ordering::SeqCst), total, "it kept playing");
        }
        assert!(stream.latency_frames() > 0);

        drop(stream);
        assert_eq!(state(device), before);
        assert_eq!(Arc::strong_count(&played), 1, "the renderer was freed");
    }

    /// Interrupts whatever is playing, so it only runs when asked for.
    #[test]
    #[ignore = "switches the default output device through all its formats"]
    fn every_listed_format_can_be_set_and_undone() {
        let Some((device, info)) = default_device() else {
            return;
        };
        let before = state(device);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::new(Events::default());
        events.subscribe(Arc::new({
            let heard = Arc::clone(&heard);
            move |event| heard.lock().push(event)
        }));
        for &format in &info.formats {
            for exclusive in [false, true] {
                let silence = Silence(Arc::default());
                let stream = Stream::open(&info.id, format, exclusive, silence, &events)
                    .unwrap_or_else(|error| panic!("{format:?}: {error}"));
                let (now, owner) = state(device);
                assert_eq!(now.nominal_rate as u32, format.sample_rate);
                assert_eq!(now.physical.bits, u32::from(format.bits));
                if exclusive {
                    assert_eq!(owner, process::id() as i32);
                }
                drop(stream);
                assert_eq!(state(device), before, "{format:?} was not undone");
            }
        }
        thread::sleep(Duration::from_millis(500));
        assert_eq!(*heard.lock(), [], "its own switches are not news");
    }

    #[test]
    fn a_stream_usage_is_as_long_as_the_system_expects() {
        // A pointer, a count, and one flag for each stream, with no padding.
        let mut usage = StreamUsage::new(None, 3, false);
        assert_eq!(usage.size, 24);
        assert!(!usage.any_on());
        assert!(StreamUsage::new(None, 3, true).any_on());
    }
}
