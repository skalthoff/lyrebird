use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use super::download::{Body, Shared};
use crate::ServerError;

/// A file being downloaded, or already here. Reads block until the bytes have
/// arrived; a seek past them starts a ranged request there. After a dropped
/// connection it resumes by range, and errors only when retries run out. A
/// read after that tries again.
///
/// When every reader of a track is dropped, its download stops. What has
/// arrived is kept, and the next reader goes on from there.
pub struct RemoteFile {
    shared: Arc<Shared>,
    /// Tells the readers of one track apart.
    id: u64,
    at: u64,
    cancelled: Arc<AtomicBool>,
}

impl RemoteFile {
    pub(super) fn new(shared: Arc<Shared>, body: Option<Body>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        shared.add_reader(id, body);
        Self {
            shared,
            id,
            at: 0,
            cancelled: Arc::default(),
        }
    }

    pub fn len(&self) -> u64 {
        self.shared.size
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Makes a blocked or later read fail at once, from any thread.
    pub fn canceller(&self) -> Canceller {
        Canceller {
            shared: Arc::downgrade(&self.shared),
            cancelled: self.cancelled.clone(),
        }
    }
}

/// Doesn't keep the file in use.
#[derive(Clone)]
pub struct Canceller {
    shared: Weak<Shared>,
    cancelled: Arc<AtomicBool>,
}

impl Canceller {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(shared) = self.shared.upgrade() {
            shared.wake_readers();
        }
    }
}

impl Read for RemoteFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        if buf.is_empty() || self.at >= self.shared.size {
            return Ok(0);
        }
        let end = self.shared.wait_for(self.id, self.at, &self.cancelled)?;
        let most = usize::try_from(end - self.at).unwrap_or(usize::MAX);
        let most = most.min(buf.len());
        let read = self.shared.read_at(&mut buf[..most], self.at)?;
        if read == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for RemoteFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let to = match pos {
            SeekFrom::Start(to) => Some(to),
            SeekFrom::End(by) => self.shared.size.checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        let to = to.ok_or(io::Error::new(
            ErrorKind::InvalidInput,
            "a seek before the start",
        ))?;
        if to != self.at {
            self.at = to;
            self.shared.expect(self.id, to);
        }
        Ok(to)
    }
}

impl Drop for RemoteFile {
    fn drop(&mut self) {
        self.shared.remove_reader(self.id);
    }
}

pub(super) fn cancelled() -> io::Error {
    // Not `Interrupted`, which makes callers read again.
    io::Error::new(ErrorKind::ConnectionAborted, "the read was cancelled")
}

pub(super) fn read_error(error: ServerError) -> io::Error {
    let kind = match error {
        ServerError::Unreachable(_) => ErrorKind::HostUnreachable,
        ServerError::NotFound => ErrorKind::NotFound,
        ServerError::Unauthorized | ServerError::Forbidden => ErrorKind::PermissionDenied,
        ServerError::DiskFull => ErrorKind::StorageFull,
        _ => ErrorKind::Other,
    };
    io::Error::new(kind, error)
}
