//! Original files, streamed through a cache on disk.
//!
//! Each track has a data file, sparse while it is incomplete, and a record of
//! which parts are present. The record's own date says when it was last
//! played. A record never lists bytes that haven't reached the disk.

mod download;
mod file;
mod ranges;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use lyre_model::ItemId;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;

use crate::http::retrying;
use crate::{Client, Result, ServerError};
use download::{Body, Shared, open_audio};
pub use file::{Canceller, RemoteFile};
use ranges::Ranges;

/// Holds whole files up to a byte budget; the least recently played goes
/// first. Files in use are never removed, so the budget can be exceeded by
/// what is playing. Use one folder per server, and one process per folder.
pub struct AudioCache {
    folder: PathBuf,
    max_bytes: u64,
    runtime: Handle,
    tuning: Tuning,
    index: Mutex<HashMap<ItemId, Entry>>,
    /// Makes two calls for the same track take turns.
    opening: Mutex<HashMap<ItemId, Weak<tokio::sync::Mutex<()>>>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tuning {
    /// How long a running download may go without data.
    pub stall: Duration,
    pub backoff: Duration,
    /// Failures in a row, with nothing received in between.
    pub retries: u32,
    /// A reader this many bytes ahead of the download waits for it; further
    /// ahead, it gets its own request.
    pub near: u64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            stall: Duration::from_secs(10),
            backoff: Duration::from_millis(250),
            retries: 6,
            near: 512 * 1024,
        }
    }
}

struct Entry {
    record: Record,
    /// Bytes on disk. While the file is in use, `record` lags behind.
    present: Arc<AtomicU64>,
    /// The rest is on its way, so the file counts whole.
    downloading: bool,
    used: SystemTime,
    live: Weak<Shared>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    /// Name of the data file. Every download has its own, so a record can't
    /// come to describe another download's bytes.
    data: String,
    size: u64,
    last_modified: Option<String>,
    present: Ranges,
}

impl Entry {
    fn in_use(&self) -> bool {
        self.live.strong_count() > 0
    }

    fn present(&self) -> u64 {
        self.present.load(Ordering::Relaxed)
    }

    fn claimed(&self) -> u64 {
        if self.downloading && self.in_use() {
            self.record.size
        } else {
            self.present()
        }
    }
}

impl AudioCache {
    /// `runtime` runs the downloads.
    pub fn open(folder: &Path, max_bytes: u64, runtime: Handle) -> io::Result<Arc<Self>> {
        Self::with_tuning(folder, max_bytes, runtime, Tuning::default())
    }

    pub(crate) fn with_tuning(
        folder: &Path,
        max_bytes: u64,
        runtime: Handle,
        tuning: Tuning,
    ) -> io::Result<Arc<Self>> {
        fs::create_dir_all(folder)?;
        let cache = Self {
            folder: folder.to_owned(),
            max_bytes,
            runtime,
            tuning,
            index: Mutex::new(scan(folder)?),
            opening: Mutex::default(),
        };
        cache.make_room(&mut cache.index.lock());
        Ok(Arc::new(cache))
    }

    /// Returns at once from the disk when the file is complete there, and
    /// otherwise as soon as the server has answered. The download goes on to
    /// the end of the file even if the reader falls behind, so a network drop
    /// is only heard once the buffered part runs out.
    ///
    /// A complete file isn't checked against the server again; call `remove`
    /// when the track's file is known to have changed.
    pub async fn file(self: &Arc<Self>, client: &Client, track: ItemId) -> Result<RemoteFile> {
        let turn = self.turn(track);
        let _turn = turn.lock().await;
        if let Some(shared) = self.live(track) {
            self.touch(track);
            return Ok(RemoteFile::new(shared, None));
        }
        if let Some((record, data)) = self.stored(track) {
            let gap = record.present.gap_from(0, record.size);
            // In use from here on, so that nothing removes it in the meantime.
            let shared = self.share(client, track, record, data);
            let Some(gap) = gap else {
                return Ok(RemoteFile::new(shared, None));
            };
            let resumed = retrying(self.tuning.backoff, || {
                open_audio(client, track, Some(gap.clone()))
            });
            match resumed.await {
                Ok(body) if shared.is_same_file(&body) => {
                    return Ok(self.download(shared, body));
                }
                // The part asked for no longer exists in the server's file.
                Ok(_) | Err(ServerError::Status { status: 416, .. }) => self.remove(track),
                Err(error) => return Err(error),
            }
        }
        let body = retrying(self.tuning.backoff, || open_audio(client, track, None)).await?;
        let (record, data) = self.create(track, &body).map_err(disk_error)?;
        let shared = self.share(client, track, record, data);
        Ok(self.download(shared, body))
    }

    /// Makes room only now, so that a request that failed costs no other file.
    fn download(&self, shared: Arc<Shared>, body: Body) -> RemoteFile {
        let mut index = self.index.lock();
        if let Some(entry) = index.get_mut(&shared.track) {
            entry.downloading = true;
        }
        self.make_room(&mut index);
        drop(index);
        RemoteFile::new(shared, Some(body))
    }

    /// True when the whole file is here.
    pub fn contains(&self, track: ItemId) -> bool {
        self.index.lock().get(&track).is_some_and(|e| {
            // The system may have emptied the folder.
            e.present() == e.record.size && self.folder.join(&e.record.data).exists()
        })
    }

    /// How long the file was when its download began, whether or not all of it
    /// is here.
    pub fn size_of(&self, track: ItemId) -> Option<u64> {
        self.index.lock().get(&track).map(|e| e.record.size)
    }

    pub fn used_bytes(&self) -> u64 {
        self.index.lock().values().map(Entry::present).sum()
    }

    /// Forgets one track. Whoever is reading it can go on; the next `file`
    /// asks the server.
    pub fn remove(&self, track: ItemId) {
        self.discard(track, None);
    }

    /// With `data`, only if that is still the track's file.
    fn discard(&self, track: ItemId, data: Option<&str>) {
        let mut index = self.index.lock();
        let entry = index.get(&track);
        if entry.is_none_or(|e| data.is_some_and(|data| data != e.record.data)) {
            return;
        }
        if let Some(entry) = index.remove(&track)
            && let Err(error) = self.delete(track, &entry.record)
        {
            tracing::warn!(%error, "can't remove a cached file");
        }
    }

    /// Removes everything that isn't in use.
    pub fn clear(&self) -> io::Result<()> {
        let mut result = Ok(());
        self.index.lock().retain(|track, entry| {
            if entry.in_use() {
                return true;
            }
            if let Err(error) = self.delete(*track, &entry.record) {
                result = Err(error);
            }
            false
        });
        result
    }

    fn turn(&self, track: ItemId) -> Arc<tokio::sync::Mutex<()>> {
        let mut opening = self.opening.lock();
        opening.retain(|_, turn| turn.strong_count() > 0);
        if let Some(turn) = opening.get(&track).and_then(Weak::upgrade) {
            return turn;
        }
        let turn = Arc::default();
        opening.insert(track, Arc::downgrade(&turn));
        turn
    }

    fn live(&self, track: ItemId) -> Option<Arc<Shared>> {
        self.index.lock().get(&track)?.live.upgrade()
    }

    /// What an earlier download left, unless its file has gone.
    fn stored(&self, track: ItemId) -> Option<(Record, File)> {
        let record = self.index.lock().get(&track)?.record.clone();
        let data = File::options()
            .read(true)
            .write(true)
            .open(self.folder.join(&record.data));
        if let Ok(data) = data
            && data
                .metadata()
                .is_ok_and(|m| m.len() >= record.present.end())
        {
            return Some((record, data));
        }
        tracing::info!(%track, "a cached file has gone");
        self.remove(track);
        None
    }

    fn create(&self, track: ItemId, body: &Body) -> io::Result<(Record, File)> {
        // The system may have removed the folder since `open`.
        fs::create_dir_all(&self.folder)?;
        let name = format!("{track}-{:016x}.audio", fastrand::u64(..));
        let data = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.folder.join(&name))?;
        let record = Record {
            data: name,
            size: body.size,
            last_modified: body.last_modified.clone(),
            present: Ranges::default(),
        };
        Ok((record, data))
    }

    /// Puts a file in use.
    fn share(
        self: &Arc<Self>,
        client: &Client,
        track: ItemId,
        record: Record,
        data: File,
    ) -> Arc<Shared> {
        let present = Arc::new(AtomicU64::new(record.present.total()));
        let shared = Arc::new(Shared::new(
            self.clone(),
            client.clone(),
            track,
            &record,
            data,
            present.clone(),
        ));
        let entry = Entry {
            record,
            present,
            downloading: false,
            used: SystemTime::now(),
            live: Arc::downgrade(&shared),
        };
        self.index.lock().insert(track, entry);
        self.touch(track);
        shared
    }

    fn touch(&self, track: ItemId) {
        let now = SystemTime::now();
        if let Some(entry) = self.index.lock().get_mut(&track) {
            entry.used = now;
        }
        let record = File::options().write(true).open(self.record_path(track));
        // There is no record yet when the download has just begun.
        if let Ok(record) = record
            && let Err(error) = record.set_modified(now)
        {
            tracing::debug!(%error, "can't note when a file was played");
        }
    }

    /// Writes down which bytes are present, after making sure they are.
    fn save(&self, shared: &Shared) -> io::Result<()> {
        let present = shared.ranges();
        shared.sync()?;
        let mut index = self.index.lock();
        let Some(entry) = index.get_mut(&shared.track) else {
            return Ok(());
        };
        if entry.record.data != shared.data {
            return Ok(());
        }
        entry.record.present = present;
        let path = self.record_path(shared.track);
        let unfinished = path.with_extension("tmp");
        fs::write(&unfinished, serde_json::to_vec(&entry.record)?)?;
        // The date is when it was played, not when the download got here.
        File::options()
            .write(true)
            .open(&unfinished)?
            .set_modified(entry.used)?;
        fs::rename(&unfinished, &path)
    }

    /// The last reader and the download have let go.
    fn release(&self, track: ItemId, data: &str, present: Ranges) {
        let mut index = self.index.lock();
        if let Some(entry) = index.get_mut(&track)
            && entry.record.data == data
            && !entry.in_use()
        {
            entry.record.present = present;
            if entry.present() == 0 {
                let record = entry.record.clone();
                index.remove(&track);
                if let Err(error) = self.delete(track, &record) {
                    tracing::warn!(%error, "can't remove an empty cached file");
                }
            }
        }
        self.make_room(&mut index);
    }

    fn make_room(&self, index: &mut HashMap<ItemId, Entry>) {
        let mut used: u64 = index.values().map(Entry::claimed).sum();
        if used <= self.max_bytes {
            return;
        }
        let mut idle: Vec<_> = index
            .iter()
            .filter(|(_, e)| !e.in_use())
            .map(|(track, e)| (e.used, *track))
            .collect();
        idle.sort_unstable();
        for (_, track) in idle {
            if used <= self.max_bytes {
                return;
            }
            let Some(entry) = index.remove(&track) else {
                continue;
            };
            used -= entry.present();
            if let Err(error) = self.delete(track, &entry.record) {
                tracing::warn!(%error, "can't remove a cached file");
            }
        }
    }

    /// The record goes first: data without one is cleaned up by `scan`.
    fn delete(&self, track: ItemId, record: &Record) -> io::Result<()> {
        gone(fs::remove_file(self.record_path(track)))?;
        gone(fs::remove_file(self.folder.join(&record.data)))
    }

    fn record_path(&self, track: ItemId) -> PathBuf {
        self.folder.join(format!("{track}.json"))
    }
}

/// Reads every record, and removes data that none of them describes.
fn scan(folder: &Path) -> io::Result<HashMap<ItemId, Entry>> {
    let mut index = HashMap::new();
    let mut leftovers = Vec::new();
    for file in fs::read_dir(folder)? {
        let path = file?.path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("json") => match read_record(folder, &path) {
                Some((track, entry)) => drop(index.insert(track, entry)),
                None => leftovers.push(path),
            },
            Some("audio" | "tmp") => leftovers.push(path),
            _ => {}
        }
    }
    let kept: HashSet<PathBuf> = index
        .values()
        .map(|e: &Entry| folder.join(&e.record.data))
        .collect();
    for path in leftovers.iter().filter(|p| !kept.contains(*p)) {
        if let Err(error) = fs::remove_file(path) {
            tracing::warn!(%error, "can't clean up the audio cache");
        }
    }
    Ok(index)
}

fn read_record(folder: &Path, path: &Path) -> Option<(ItemId, Entry)> {
    let track: ItemId = path.file_stem()?.to_str()?.parse().ok()?;
    let record: Record = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let used = fs::metadata(path).ok()?.modified().ok()?;
    let name = Path::new(&record.data);
    if name.file_name()? != name.as_os_str() {
        return None;
    }
    let on_disk = fs::metadata(folder.join(name)).ok()?.len();
    let end = record.present.end();
    if !record.present.is_sound() || end > on_disk || end > record.size {
        return None;
    }
    let entry = Entry {
        present: Arc::new(AtomicU64::new(record.present.total())),
        record,
        downloading: false,
        used,
        live: Weak::new(),
    };
    Some((track, entry))
}

/// Something that is already gone doesn't have to be removed.
fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn disk_error(error: io::Error) -> ServerError {
    match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => ServerError::DiskFull,
        _ => ServerError::Disk(error.to_string()),
    }
}
