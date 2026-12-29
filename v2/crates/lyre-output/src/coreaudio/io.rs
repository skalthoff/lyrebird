//! What runs in the device's callback.
//!
//! The callback may still be inside `render` when the stream is stopped from
//! another thread. A gate settles that: the callback works only after moving it
//! from open to busy, and closing it waits until it is no longer busy.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::slice;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use lyre_engine::Renderer;
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};

/// Frames rendered at a time. A longer cycle takes several turns, so no buffer
/// size the system picks needs more memory.
const SCRATCH_FRAMES: usize = 1024;

const CLOSED: u8 = 0;
const OPEN: u8 = 1;
const BUSY: u8 = 2;

/// The engine's side of the callback, or a stand-in for it in tests.
pub(crate) trait Render: Send {
    /// Fills `out`, interleaved stereo.
    fn render(&mut self, out: &mut [f32]);
}

impl Render for Renderer {
    fn render(&mut self, out: &mut [f32]) {
        Renderer::render(self, out);
    }
}

/// What the callback gets as its client data.
pub(crate) struct Io<R> {
    gate: AtomicU8,
    source: UnsafeCell<Source<R>>,
}

struct Source<R> {
    renderer: R,
    scratch: Box<[f32]>,
}

// SAFETY: `source` is only touched by whoever moved `gate` from OPEN to BUSY,
// which one thread at a time can do, and by dropping an `Io`, which needs it
// unshared. `R` crosses to the callback's thread, so it has to be Send.
unsafe impl<R: Send> Sync for Io<R> {}

impl<R: Render> Io<R> {
    /// Starts closed.
    pub fn new(renderer: R) -> Self {
        Self {
            gate: AtomicU8::new(CLOSED),
            source: UnsafeCell::new(Source {
                renderer,
                scratch: vec![0.0; SCRATCH_FRAMES * 2].into_boxed_slice(),
            }),
        }
    }

    /// Lets the callback play from now on.
    pub fn open(&self) {
        // A failure means the gate was open or busy already.
        let _ = self
            .gate
            .compare_exchange(CLOSED, OPEN, Ordering::Release, Ordering::Relaxed);
    }

    /// Returns true once the callback can't reach the renderer any more, or
    /// false if it was still busy after `patience`.
    pub fn close(&self, patience: Duration) -> bool {
        let start = Instant::now();
        loop {
            match self
                .gate
                .compare_exchange(OPEN, CLOSED, Ordering::Acquire, Ordering::Relaxed)
            {
                Ok(_) | Err(CLOSED) => return true,
                Err(_) if start.elapsed() >= patience => return false,
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// Runs `work` unless the gate is shut.
    fn with_source(&self, work: impl FnOnce(&mut Source<R>)) {
        if self
            .gate
            .compare_exchange(OPEN, BUSY, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        // SAFETY: this thread moved the gate to BUSY, so until it moves it on
        // nobody else gets here, and `close` keeps the owner waiting.
        work(unsafe { &mut *self.source.get() });
        self.gate.store(OPEN, Ordering::Release);
    }
}

/// The IOProc. With the gate shut it writes nothing, which is silence: the
/// system hands over zeroed buffers.
///
/// # Safety
///
/// `client` must point to a live `Io<R>`, and `output` to a buffer list whose
/// buffers are valid for the byte counts they state.
pub(crate) unsafe extern "C-unwind" fn io_proc<R: Render>(
    _device: u32,
    _now: NonNull<AudioTimeStamp>,
    _input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: the caller promises a live `Io<R>`, and it is only ever shared.
    let io = unsafe { &*client.cast::<Io<R>>() };
    io.with_source(|source| {
        // SAFETY: the caller promises valid buffers. They belong to this
        // callback until it returns.
        unsafe { fill(source, output) }
    });
    0
}

/// Plays into every buffer of `list`: left and right into the device's first
/// two channels, silence into the rest. An interleaved stream has one buffer
/// for all its channels, a non-interleaved one has a buffer for each.
///
/// # Safety
///
/// `list` must point to a buffer list whose buffers are valid for the byte
/// counts they state, and nobody else may use them during the call.
unsafe fn fill<R: Render>(source: &mut Source<R>, list: NonNull<AudioBufferList>) {
    let list = list.as_ptr();
    // SAFETY: the caller promises a valid list. Its `mBuffers` is declared with
    // one element but holds `mNumberBuffers`, so the pointer to them is taken
    // from the list's own and not through a reference to that one element.
    let buffers = unsafe {
        let first = (&raw const (*list).mBuffers).cast::<AudioBuffer>();
        slice::from_raw_parts(first, (*list).mNumberBuffers as usize)
    };
    let frames = buffers.iter().find_map(frames_in).unwrap_or(0);

    let mut done = 0;
    while done < frames {
        let count = (frames - done).min(source.scratch.len() / 2);
        let stereo = &mut source.scratch[..count * 2];
        source.renderer.render(stereo);

        let mut first_channel = 0;
        for buffer in buffers {
            let channels = buffer.mNumberChannels as usize;
            if let Some(available) = frames_in(buffer) {
                let count = count.min(available.saturating_sub(done));
                // SAFETY: `frames_in` found the buffer present and aligned, and
                // `done + count` frames of `channels` samples fit in its bytes.
                // It holds floats because the stream's format was checked when
                // it was opened.
                let out = unsafe {
                    let start = buffer.mData.cast::<f32>().add(done * channels);
                    slice::from_raw_parts_mut(start, count * channels)
                };
                spread(stereo, first_channel, channels, out);
            }
            first_channel += channels;
        }
        done += count;
    }
}

/// How many frames of floats fit. None for a buffer the system switched off.
fn frames_in(buffer: &AudioBuffer) -> Option<usize> {
    let samples = buffer.mData.cast::<f32>();
    if samples.is_null() || !samples.is_aligned() {
        return None;
    }
    (buffer.mDataByteSize as usize / size_of::<f32>())
        .checked_div(buffer.mNumberChannels as usize)
        .filter(|&frames| frames > 0)
}

/// Copies stereo frames into a buffer that holds `channels` of the device's
/// channels, from `first_channel` on.
fn spread(stereo: &[f32], first_channel: usize, channels: usize, out: &mut [f32]) {
    if first_channel == 0 && channels == 2 {
        out.copy_from_slice(&stereo[..out.len()]);
        return;
    }
    for (frame, out) in stereo.chunks_exact(2).zip(out.chunks_exact_mut(channels)) {
        for (channel, sample) in (first_channel..).zip(out) {
            *sample = frame.get(channel).copied().unwrap_or(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::*;

    /// Counts up, so that a lost, repeated or swapped sample shows.
    struct Counter {
        next: f32,
    }

    impl Render for Counter {
        fn render(&mut self, out: &mut [f32]) {
            for sample in out {
                *sample = self.next;
                self.next += 1.0;
            }
        }
    }

    /// A buffer list as the system lays it out, with a longer array at the end
    /// than its type says.
    struct Cycle {
        list: Vec<u64>,
        buffers: Vec<Vec<f32>>,
    }

    impl Cycle {
        /// One buffer for each entry of `channels`.
        fn new(channels: &[u32], frames: usize) -> Self {
            let mut buffers: Vec<Vec<f32>> = channels
                .iter()
                .map(|&channels| vec![-1.0; channels as usize * frames])
                .collect();
            let mut list = vec![0_u64; 1 + 2 * channels.len()];
            let head = list.as_mut_ptr().cast::<AudioBufferList>();
            // SAFETY: the allocation holds the 8-byte head and a 16-byte entry
            // for each buffer, at an 8-byte alignment.
            unsafe {
                (*head).mNumberBuffers = channels.len() as u32;
                let entries = (&raw mut (*head).mBuffers).cast::<AudioBuffer>();
                for (index, buffer) in buffers.iter_mut().enumerate() {
                    entries.add(index).write(AudioBuffer {
                        mNumberChannels: channels[index],
                        mDataByteSize: size_of_val(buffer.as_slice()) as u32,
                        mData: buffer.as_mut_ptr().cast(),
                    });
                }
            }
            Self { list, buffers }
        }

        fn switch_off(&mut self, index: usize) {
            let head = self.list.as_mut_ptr().cast::<AudioBufferList>();
            // SAFETY: `new` wrote an entry for every buffer.
            unsafe {
                let entries = (&raw mut (*head).mBuffers).cast::<AudioBuffer>();
                (*entries.add(index)).mData = std::ptr::null_mut();
            }
        }

        fn run<R: Render>(&mut self, io: &Io<R>) {
            // SAFETY: a time stamp is plain numbers, for which zero is valid.
            let mut time: AudioTimeStamp = unsafe { std::mem::zeroed() };
            let time = NonNull::from(&mut time);
            let list = NonNull::new(self.list.as_mut_ptr().cast()).expect("not null");
            let client = std::ptr::from_ref(io).cast_mut().cast();
            // SAFETY: `io` outlives the call, and `new` built the list with
            // each buffer's true size.
            unsafe { io_proc::<R>(0, time, list, time, list, time, client) };
        }
    }

    fn playing() -> Io<Counter> {
        let io = Io::new(Counter { next: 0.0 });
        io.open();
        io
    }

    fn lefts(from: usize, frames: usize) -> Vec<f32> {
        (from..from + frames)
            .map(|frame| (frame * 2) as f32)
            .collect()
    }

    fn rights(from: usize, frames: usize) -> Vec<f32> {
        lefts(from, frames).iter().map(|left| left + 1.0).collect()
    }

    #[test]
    fn interleaved_stereo_arrives_in_order_at_any_cycle_length() {
        let io = playing();
        let mut heard = Vec::new();
        for frames in [1, 480, SCRATCH_FRAMES, SCRATCH_FRAMES * 3 + 7] {
            let mut cycle = Cycle::new(&[2], frames);
            cycle.run(&io);
            heard.append(&mut cycle.buffers[0]);
        }
        let expected: Vec<f32> = (0..heard.len()).map(|sample| sample as f32).collect();
        assert!(heard == expected);
    }

    #[test]
    fn separate_buffers_get_one_channel_each() {
        let io = playing();
        let frames = SCRATCH_FRAMES + 5;
        for turn in 0..2 {
            let mut cycle = Cycle::new(&[1, 1, 1], frames);
            cycle.run(&io);
            assert!(cycle.buffers[0] == lefts(turn * frames, frames));
            assert!(cycle.buffers[1] == rights(turn * frames, frames));
            assert!(cycle.buffers[2] == vec![0.0; frames]);
        }
    }

    #[test]
    fn extra_channels_and_streams_are_silent() {
        let io = playing();
        let mut cycle = Cycle::new(&[4, 2], 3);
        cycle.run(&io);
        assert_eq!(
            cycle.buffers[0],
            [0.0, 1.0, 0.0, 0.0, 2.0, 3.0, 0.0, 0.0, 4.0, 5.0, 0.0, 0.0]
        );
        assert_eq!(cycle.buffers[1], [0.0; 6]);
    }

    #[test]
    fn a_stream_that_is_switched_off_is_skipped() {
        let io = playing();
        let mut cycle = Cycle::new(&[2, 2], 4);
        cycle.switch_off(1);
        cycle.run(&io);
        assert_eq!(cycle.buffers[0], [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);

        let mut nothing = Cycle::new(&[2], 4);
        nothing.switch_off(0);
        nothing.run(&io);
        let mut next = Cycle::new(&[2], 1);
        next.run(&io);
        assert_eq!(next.buffers[0], [8.0, 9.0], "no frame was used up");
    }

    #[test]
    fn a_closed_gate_uses_up_no_frames() {
        let io = playing();
        let mut cycle = Cycle::new(&[2], 2);
        cycle.run(&io);
        assert!(io.close(Duration::ZERO));
        cycle.run(&io);
        assert_eq!(cycle.buffers[0], [0.0, 1.0, 2.0, 3.0]);
        io.open();
        cycle.run(&io);
        assert_eq!(cycle.buffers[0], [4.0, 5.0, 6.0, 7.0]);
    }

    /// Stays inside `render` until it is let go.
    struct Held {
        inside: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl Render for Held {
        fn render(&mut self, _out: &mut [f32]) {
            self.inside.store(true, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                thread::yield_now();
            }
            self.inside.store(false, Ordering::SeqCst);
        }
    }

    #[test]
    fn closing_waits_for_a_callback_that_is_running() {
        let inside = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let io = Io::new(Held {
            inside: inside.clone(),
            release: release.clone(),
        });
        io.open();
        thread::scope(|scope| {
            scope.spawn(|| Cycle::new(&[2], 1).run(&io));
            while !inside.load(Ordering::SeqCst) {
                thread::yield_now();
            }
            assert!(!io.close(Duration::from_millis(5)), "it is still inside");
            release.store(true, Ordering::SeqCst);
            assert!(io.close(Duration::from_secs(10)));
            assert!(!inside.load(Ordering::SeqCst));
        });
    }
}
