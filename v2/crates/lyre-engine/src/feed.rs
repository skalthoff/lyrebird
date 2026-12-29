//! Reads and decodes one track on a thread of its own.
//!
//! One thread per track, because a read that waits for the network can't be
//! interrupted from outside: this way it holds up only its own track, and the
//! worker can drop it and go on.

use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, TryRecvError};
use lyre_signal::SourceFormat;

use crate::MediaSource;
use crate::decode::{DecodeError, Decoder};

/// Frames per message. Small enough to start soon, large enough to keep the
/// worker asleep most of the time.
const BATCH: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FileInfo {
    pub format: SourceFormat,
    pub total: Option<u64>,
    /// `total`, or a guess at it.
    pub estimate: Option<u64>,
}

pub(crate) enum Feed {
    Opened(FileInfo),
    /// Samples from here on start at this frame.
    Landed(u64),
    Samples(Vec<f64>),
    End,
    Failed(DecodeError),
    /// Nothing more will come, not even after a seek.
    Over(DecodeError),
}

/// A feed with its origin, so that what was sent before a seek or by a dropped
/// track can be told apart.
pub(crate) struct Fed {
    pub feeder: u64,
    pub serial: u64,
    pub feed: Feed,
}

enum Order {
    /// Decode up to this frame.
    Until(u64),
    Seek {
        to: Duration,
        serial: u64,
    },
}

/// The worker's end. Dropping it ends the thread at the next opportunity.
pub(crate) struct Feeder {
    pub id: u64,
    pub serial: u64,
    until: u64,
    orders: Sender<Order>,
}

impl Feeder {
    pub fn new(
        id: u64,
        source: Box<dyn MediaSource>,
        extension: Option<String>,
        start: Duration,
        send: impl Fn(Fed) + Send + 'static,
    ) -> Self {
        let (orders, inbox) = crossbeam_channel::unbounded();
        let mut outlet = Outlet {
            feeder: id,
            serial: 0,
            is_over: false,
            send: Box::new(send),
        };
        let task = move || {
            if let Err(error) = run(source, extension.as_deref(), start, &inbox, &mut outlet) {
                outlet.put(Feed::Over(error));
            }
            outlet.is_over = true;
        };
        // If the thread can't start, dropping the outlet reports it.
        let _ = thread::Builder::new()
            .name("lyre-decode".into())
            .spawn(task);
        Self {
            id,
            serial: 0,
            until: 0,
            orders,
        }
    }

    /// Lets decoding run up to `frame`. Small steps are saved up.
    pub fn allow(&mut self, frame: u64, step: u64) {
        if self.until == 0 || frame >= self.until.saturating_add(step) {
            self.until = frame;
            let _ = self.orders.send(Order::Until(frame));
        }
    }

    pub fn allowed(&self) -> u64 {
        self.until
    }

    pub fn seek(&mut self, to: Duration) {
        self.serial += 1;
        self.until = 0;
        let serial = self.serial;
        let _ = self.orders.send(Order::Seek { to, serial });
    }
}

struct Outlet {
    feeder: u64,
    serial: u64,
    is_over: bool,
    send: Box<dyn Fn(Fed) + Send>,
}

impl Outlet {
    fn put(&self, feed: Feed) {
        (self.send)(Fed {
            feeder: self.feeder,
            serial: self.serial,
            feed,
        });
    }
}

impl Drop for Outlet {
    /// A decoder that panics on a strange file must not leave the worker
    /// waiting for ever.
    fn drop(&mut self) {
        if !self.is_over {
            self.put(Feed::Over(DecodeError::Corrupt(
                "the decoder gave up on it".into(),
            )));
        }
    }
}

fn run(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    start: Duration,
    orders: &Receiver<Order>,
    outlet: &mut Outlet,
) -> Result<(), DecodeError> {
    let mut decoder = Decoder::open(source, extension)?;
    let info = FileInfo {
        format: decoder.format(),
        total: decoder.total_frames(),
        estimate: decoder.estimated_frames(),
    };
    outlet.put(Feed::Opened(info));

    let (mut at, mut until, mut done) = (0, 0, false);
    let mut seek = Some(start);
    loop {
        // Work is only looked for while there is none; the last seek counts.
        loop {
            let idle = seek.is_none() && (done || at >= until);
            let order = match orders.try_recv() {
                Err(TryRecvError::Empty) if idle => orders.recv().ok(),
                Err(TryRecvError::Empty) => break,
                order => order.ok(),
            };
            match order {
                Some(Order::Until(frame)) => until = frame,
                Some(Order::Seek { to, serial }) => {
                    outlet.serial = serial;
                    until = 0;
                    seek = Some(to);
                }
                None => return Ok(()),
            }
        }
        if let Some(to) = seek.take() {
            let goal = frames_in(to, info.format.sample_rate);
            let landed = if goal == at {
                Ok(at)
            } else {
                decoder.seek(goal)
            };
            done = landed.is_err();
            match landed {
                Ok(frame) => {
                    at = frame;
                    outlet.put(Feed::Landed(frame));
                }
                Err(error) => {
                    // The decoder may have stopped anywhere.
                    at = u64::MAX;
                    outlet.put(Feed::Failed(error));
                }
            }
            continue;
        }

        let mut samples = Vec::with_capacity(4 * BATCH);
        let mut end = None;
        while samples.len() < 2 * BATCH && end.is_none() {
            match decoder.next(&mut samples) {
                Ok(0) => end = Some(Feed::End),
                Ok(_) => {}
                Err(error) => end = Some(Feed::Failed(error)),
            }
        }
        at += samples.len() as u64 / 2;
        if !samples.is_empty() {
            outlet.put(Feed::Samples(samples));
        }
        if let Some(end) = end {
            done = true;
            outlet.put(end);
        }
    }
}

/// The frame nearest to `time`.
pub(crate) fn frames_in(time: Duration, rate: u32) -> u64 {
    const SECOND: u128 = 1_000_000_000;
    let frames = (time.as_nanos() * u128::from(rate) + SECOND / 2) / SECOND;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

/// The time at which frame `frames` starts.
pub(crate) fn time_of(frames: u64, rate: u32) -> Duration {
    let rate = u64::from(rate.max(1));
    let rest = (frames % rate) * 1_000_000_000 / rate;
    Duration::new(frames / rate, rest as u32)
}

#[cfg(test)]
mod tests {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    use super::*;

    /// Fails the first read past the middle.
    struct Flaky {
        bytes: Cursor<Vec<u8>>,
        failed: bool,
    }

    impl Read for Flaky {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let is_late = self.bytes.position() > self.bytes.get_ref().len() as u64 / 2;
            if is_late && !std::mem::replace(&mut self.failed, true) {
                return Err(io::Error::other("the connection dropped"));
            }
            self.bytes.read(buffer)
        }
    }

    impl Seek for Flaky {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(to)
        }
    }

    impl MediaSource for Flaky {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(self.bytes.get_ref().len() as u64)
        }
    }

    #[test]
    fn a_seek_after_a_failed_one_starts_from_the_right_place() {
        const FRAMES: u32 = 400_000;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0".to_vec();
        bytes[4..8].copy_from_slice(&(36 + 4 * FRAMES).to_le_bytes());
        bytes.extend(
            [44_100, 4 * 44_100, 0x10_0004]
                .map(u32::to_le_bytes)
                .as_flattened(),
        );
        bytes.extend(b"data");
        bytes.extend((4 * FRAMES).to_le_bytes());
        // Every frame holds its own number.
        bytes.extend((0..FRAMES).flat_map(u32::to_le_bytes));
        let source = Flaky {
            bytes: Cursor::new(bytes),
            failed: false,
        };
        let (send, fed) = crossbeam_channel::unbounded();
        let start = Duration::from_secs(8);
        let send = move |fed| drop(send.send(fed));
        let mut feeder = Feeder::new(1, Box::new(source), None, start, send);
        let next = || fed.recv_timeout(Duration::from_secs(5)).unwrap().feed;
        while !matches!(next(), Feed::Failed(_)) {}

        feeder.seek(Duration::ZERO);
        feeder.allow(1_000, 1);
        assert!(matches!(next(), Feed::Landed(0)));
        let Feed::Samples(samples) = next() else {
            panic!("no samples");
        };
        assert_eq!(samples[..4], [0.0, 0.0, 1.0 / 32_768.0, 0.0]);
    }
}
