//! Original files, streamed through a cache on disk.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use lyre_model::ItemId;

use crate::{Client, Result};

/// Holds whole files up to a byte budget; the least recently played goes
/// first. Files in use are never removed.
pub struct AudioCache {}

impl AudioCache {
    /// `runtime` runs the downloads.
    pub fn open(
        _folder: &Path,
        _max_bytes: u64,
        _runtime: tokio::runtime::Handle,
    ) -> std::io::Result<Arc<Self>> {
        todo!()
    }

    /// Returns at once from the disk when the file is complete there, and
    /// otherwise as soon as the server has answered. The download goes on to
    /// the end of the file even if the reader falls behind, so a network drop
    /// is only heard once the buffered part runs out.
    pub async fn file(self: &Arc<Self>, _client: &Client, _track: ItemId) -> Result<RemoteFile> {
        todo!()
    }

    pub fn contains(&self, _track: ItemId) -> bool {
        todo!()
    }

    pub fn used_bytes(&self) -> u64 {
        todo!()
    }

    pub fn clear(&self) -> std::io::Result<()> {
        todo!()
    }
}

/// A file being downloaded, or already here. Reads block until the bytes have
/// arrived; a seek past them starts a ranged request there. After a dropped
/// connection it resumes by range, and errors only when retries run out.
pub struct RemoteFile {}

impl RemoteFile {
    pub fn len(&self) -> u64 {
        todo!()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Makes a blocked or later read fail at once, from any thread.
    pub fn canceller(&self) -> Canceller {
        todo!()
    }
}

#[derive(Clone)]
pub struct Canceller {}

impl Canceller {
    pub fn cancel(&self) {
        todo!()
    }
}

impl Read for RemoteFile {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        todo!()
    }
}

impl Seek for RemoteFile {
    fn seek(&mut self, _pos: SeekFrom) -> std::io::Result<u64> {
        todo!()
    }
}
