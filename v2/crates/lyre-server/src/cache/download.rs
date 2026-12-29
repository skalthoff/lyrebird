//! One download per track. A task fetches what a reader is waiting for, then
//! what readers will come to, then the gaps they skipped, until the file is
//! whole.

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use lyre_model::ItemId;
use parking_lot::{Condvar, Mutex, MutexGuard};
use reqwest::{Method, Response, StatusCode, header};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout_at};

use super::file::{cancelled, read_error};
use super::ranges::Ranges;
use super::{AudioCache, Record, disk_error};
use crate::http::{check, delay, is_web_page, unreachable};
use crate::{Client, Result, ServerError};

/// Bytes a new record is worth. Saving one waits for the disk.
const SAVE_EVERY: u64 = 8 * 1024 * 1024;
/// With two readers far apart, each gets at least this much per request.
const FAIR_SHARE: u64 = 256 * 1024;
const LONGEST_BACKOFF: Duration = Duration::from_secs(8);

/// An answer from the server whose bytes haven't been read yet.
pub(super) struct Body {
    response: Response,
    /// The part of the file it holds.
    part: Range<u64>,
    /// The server sent the whole file although a part was asked for.
    ignored_range: bool,
    pub size: u64,
    pub last_modified: Option<String>,
}

pub(super) async fn open_audio(
    client: &Client,
    track: ItemId,
    part: Option<Range<u64>>,
) -> Result<Body> {
    let mut request = client
        .request(Method::GET, client.audio_url(track))
        .header(header::ACCEPT_ENCODING, "identity");
    if let Some(part) = &part {
        let range = format!("bytes={}-{}", part.start, part.end - 1);
        request = request.header(header::RANGE, range);
    }
    let response = check(request.send().await.map_err(unreachable)?, client.token()).await?;
    if is_web_page(&response) {
        let what = "a web page came instead of the audio file";
        return Err(ServerError::Malformed(what.into()));
    }
    let text = |name| response.headers().get(name)?.to_str().ok();
    let last_modified = text(header::LAST_MODIFIED).map(str::to_owned);
    let (part, size, ignored_range) = if response.status() == StatusCode::PARTIAL_CONTENT {
        text(header::CONTENT_RANGE)
            .and_then(content_range)
            .filter(|(sent, _)| part.as_ref().is_some_and(|p| p.start == sent.start))
            .map(|(sent, size)| (sent, size, false))
            .ok_or_else(|| ServerError::Malformed("it sent another part of the file".into()))?
    } else {
        let size = text(header::CONTENT_LENGTH)
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| ServerError::Malformed("it doesn't say how long the file is".into()))?;
        (0..size, size, part.is_some())
    };
    Ok(Body {
        response,
        part,
        ignored_range,
        size,
        last_modified,
    })
}

/// "bytes 100-199/5000"
fn content_range(value: &str) -> Option<(Range<u64>, u64)> {
    let (part, size) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = part.split_once('-')?;
    let size = size.parse().ok()?;
    let part = first.parse().ok()?..last.parse::<u64>().ok()?.checked_add(1)?;
    (part.start < part.end && part.end <= size).then_some((part, size))
}

/// What the readers of a track and its download have in common.
pub(super) struct Shared {
    cache: Arc<AudioCache>,
    client: Client,
    pub track: ItemId,
    pub data: String,
    pub size: u64,
    last_modified: Option<String>,
    file: File,
    present: Arc<AtomicU64>,
    state: Mutex<State>,
    /// For readers: bytes arrived, or won't.
    arrived: Condvar,
    /// For the download: readers moved or left.
    moved: Notify,
}

struct State {
    ranges: Ranges,
    /// Those that wait are in the order they began to.
    readers: Vec<Reader>,
    running: bool,
    failures: u64,
    failure: ServerError,
    failed_at: Instant,
    /// The server's file is another one now, so the rest can't be fetched.
    outdated: bool,
    /// The server only sends whole files, from the start.
    ignores_ranges: bool,
}

#[derive(Clone, Copy)]
struct Reader {
    id: u64,
    at: u64,
    waiting: bool,
}

/// What to fetch, and the reader waiting for it.
struct Next {
    part: Range<u64>,
    reader: Option<u64>,
}

impl State {
    fn next(&self, size: u64) -> Option<Next> {
        if self.readers.is_empty() || self.outdated {
            return None;
        }
        if let Some(reader) = self.first_waiting() {
            let part = self.ranges.gap_from(reader.at, size)?;
            let reader = Some(reader.id);
            return Some(Next { part, reader });
        }
        // What a reader will come to matters more than what it skipped.
        let ahead = self
            .readers
            .iter()
            .find_map(|r| self.ranges.gap_from(r.at, size));
        let part = ahead.or_else(|| self.ranges.gap_from(0, size))?;
        Some(Next { part, reader: None })
    }

    fn first_waiting(&self) -> Option<Reader> {
        let missing = |r: &&Reader| r.waiting && self.ranges.end_from(r.at).is_none();
        self.readers.iter().find(missing).copied()
    }

    /// Returns true when it now waits for something else than before.
    fn place(&mut self, id: u64, at: u64, waiting: bool) -> bool {
        let Some(n) = self.readers.iter().position(|r| r.id == id) else {
            return false;
        };
        let old = self.readers[n];
        let changed = waiting && !(old.waiting && old.at == at);
        self.readers[n] = Reader { id, at, waiting };
        if changed {
            self.readers[n..].rotate_left(1);
        }
        changed
    }
}

impl Shared {
    pub fn new(
        cache: Arc<AudioCache>,
        client: Client,
        track: ItemId,
        record: &Record,
        file: File,
        present: Arc<AtomicU64>,
    ) -> Self {
        Self {
            cache,
            client,
            track,
            data: record.data.clone(),
            size: record.size,
            last_modified: record.last_modified.clone(),
            file,
            present,
            state: Mutex::new(State {
                ranges: record.present.clone(),
                readers: Vec::new(),
                running: false,
                failures: 0,
                failure: ServerError::Conflict,
                failed_at: Instant::now(),
                outdated: false,
                ignores_ranges: false,
            }),
            arrived: Condvar::new(),
            moved: Notify::new(),
        }
    }

    /// There is no ETag, so these two have to tell whether a file changed.
    pub fn is_same_file(&self, body: &Body) -> bool {
        body.size == self.size && body.last_modified == self.last_modified
    }

    pub fn ranges(&self) -> Ranges {
        self.state.lock().ranges.clone()
    }

    pub fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }

    pub fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        self.file.read_at(buf, at)
    }

    pub fn wake_readers(&self) {
        // With the lock, a reader is either waiting already or yet to check.
        let _state = self.state.lock();
        self.arrived.notify_all();
    }

    pub fn add_reader(self: &Arc<Self>, id: u64, body: Option<Body>) {
        let mut state = self.state.lock();
        state.readers.push(Reader {
            id,
            at: 0,
            waiting: false,
        });
        self.start(&mut state, body);
    }

    pub fn remove_reader(&self, id: u64) {
        self.state.lock().readers.retain(|r| r.id != id);
        self.moved.notify_one();
    }

    /// Says where a reader will read next, before it does.
    pub fn expect(&self, id: u64, at: u64) {
        let mut state = self.state.lock();
        let waiting = at < self.size && state.ranges.end_from(at).is_none();
        if state.place(id, at, waiting) {
            self.moved.notify_one();
        }
    }

    /// Blocks until the byte `at` is here, and returns where the stretch that
    /// holds it ends.
    pub fn wait_for(self: &Arc<Self>, id: u64, at: u64, cancel: &AtomicBool) -> io::Result<u64> {
        let mut state = self.state.lock();
        let failures = state.failures;
        let mut waiting = false;
        let result = loop {
            if cancel.load(Ordering::SeqCst) {
                break Err(cancelled());
            }
            if let Some(end) = state.ranges.end_from(at) {
                // Playing on from what is here is the time to try again.
                if state.failure.is_transient() && state.failed_at.elapsed() > LONGEST_BACKOFF {
                    self.start(&mut state, None);
                }
                break Ok(end);
            }
            if state.outdated || state.failures != failures {
                break Err(read_error(state.failure.clone()));
            }
            if !waiting {
                waiting = true;
                if state.place(id, at, true) {
                    self.moved.notify_one();
                }
                self.start(&mut state, None);
                continue;
            }
            self.arrived.wait(&mut state);
        };
        state.place(id, at, false);
        result
    }

    /// Runs the download unless it is running or has nothing to do.
    fn start(self: &Arc<Self>, state: &mut MutexGuard<'_, State>, body: Option<Body>) {
        if state.running || state.next(self.size).is_none() {
            return;
        }
        state.running = true;
        let running = Running {
            shared: self.clone(),
            over: false,
        };
        // A runtime that has shut down drops the task here, and that locks
        // the state.
        MutexGuard::unlocked(state, || {
            self.cache.runtime.spawn(run(running, body));
        });
    }

    fn next(&self) -> Option<Next> {
        self.state.lock().next(self.size)
    }

    async fn fetch(
        self: &Arc<Self>,
        next: Next,
        body: Option<Body>,
        unsaved: &mut u64,
    ) -> Result<()> {
        let mut body = match body {
            Some(body) => body,
            None => {
                let request = open_audio(&self.client, self.track, Some(next.part.clone()));
                let body = tokio::select! {
                    body = request => body,
                    () = self.unwanted(&next) => return Ok(()),
                };
                match body {
                    Ok(body) if self.is_same_file(&body) => body,
                    Ok(_) | Err(ServerError::Status { status: 416, .. }) => {
                        return Err(ServerError::Conflict);
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        if body.ignored_range {
            self.state.lock().ignores_ranges = true;
        }
        let mut at = body.part.start;
        let mut deadline = Instant::now() + self.cache.tuning.stall;
        while !self.should_leave(&next, at, at - body.part.start) {
            let chunk = tokio::select! {
                chunk = timeout_at(deadline, body.response.chunk()) => chunk,
                () = self.moved.notified() => continue,
            };
            let chunk = chunk
                .map_err(|_| ServerError::Unreachable("the download stalled".into()))?
                .map_err(unreachable)?;
            let Some(chunk) = chunk else {
                if at < body.part.end {
                    return Err(ServerError::Unreachable("the download broke off".into()));
                }
                return Ok(());
            };
            let end = at + chunk.len() as u64;
            if end > body.part.end {
                return Err(ServerError::Malformed(
                    "more came than was announced".into(),
                ));
            }
            *unsaved += self.store(at, &chunk)?;
            at = end;
            if *unsaved >= SAVE_EVERY {
                self.save(unsaved).await;
            }
            deadline = Instant::now() + self.cache.tuning.stall;
        }
        Ok(())
    }

    /// Returns once a request isn't worth waiting for any more.
    async fn unwanted(&self, next: &Next) {
        while !self.should_leave(next, next.part.start, 0) {
            self.moved.notified().await;
        }
    }

    /// True when a running answer, now at `at`, should be dropped for
    /// something more urgent.
    fn should_leave(&self, next: &Next, at: u64, received: u64) -> bool {
        let state = self.state.lock();
        let done = state.ranges.gap_from(at, self.size).is_none();
        if done || state.readers.is_empty() || state.outdated {
            return true;
        }
        // Another request would start at the beginning again.
        if state.ignores_ranges {
            return false;
        }
        let Some(reader) = state.first_waiting() else {
            return false;
        };
        let coming = reader.at >= at && reader.at - at <= self.cache.tuning.near;
        let others_turn = received < FAIR_SHARE
            && next.reader != Some(reader.id)
            && state.readers.iter().any(|r| Some(r.id) == next.reader);
        !coming && !others_turn
    }

    /// Returns how many of the bytes are new.
    fn store(&self, at: u64, bytes: &[u8]) -> Result<u64> {
        self.file.write_all_at(bytes, at).map_err(disk_error)?;
        let mut state = self.state.lock();
        let before = state.ranges.total();
        state.ranges.insert(at, at + bytes.len() as u64);
        let now = state.ranges.total();
        self.present.store(now, Ordering::Relaxed);
        self.arrived.notify_all();
        Ok(now - before)
    }

    async fn save(self: &Arc<Self>, unsaved: &mut u64) {
        if *unsaved == 0 {
            return;
        }
        *unsaved = 0;
        let shared = self.clone();
        let saved = tokio::task::spawn_blocking(move || shared.cache.save(&shared)).await;
        if let Ok(Err(error)) = saved {
            tracing::warn!(%error, "a restart will have to fetch part of a file again");
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let ranges = std::mem::take(&mut self.state.get_mut().ranges);
        self.cache.release(self.track, &self.data, ranges);
    }
}

/// Makes sure readers hear when the download ends, even if its runtime does.
struct Running {
    shared: Arc<Shared>,
    over: bool,
}

impl Running {
    /// False when something to fetch has turned up.
    fn finish(&mut self) -> bool {
        let mut state = self.shared.state.lock();
        self.over = state.next(self.shared.size).is_none();
        state.running = !self.over;
        self.over
    }

    fn fail(&mut self, error: ServerError) {
        let mut state = self.shared.state.lock();
        state.running = false;
        state.failures += 1;
        state.failure = error;
        state.failed_at = Instant::now();
        self.over = true;
        self.shared.arrived.notify_all();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.over {
            self.fail(ServerError::Unreachable("the app is closing".into()));
        }
    }
}

async fn run(mut running: Running, mut body: Option<Body>) {
    let shared = running.shared.clone();
    let tuning = shared.cache.tuning;
    let mut unsaved = 0;
    let mut tries = 0;
    loop {
        let Some(next) = shared.next() else {
            shared.save(&mut unsaved).await;
            if running.finish() {
                return;
            }
            continue;
        };
        let before = shared.present.load(Ordering::Relaxed);
        let result = shared.fetch(next, body.take(), &mut unsaved).await;
        if shared.present.load(Ordering::Relaxed) > before {
            tries = 0;
        }
        let Err(error) = result else {
            continue;
        };
        if error.is_transient() && tries < tuning.retries {
            tracing::debug!(track = %shared.track, %error, "the download will go on");
            let wait = delay(tuning.backoff, tries, LONGEST_BACKOFF);
            tries += 1;
            // A reader that runs dry in the meantime doesn't wait it out.
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = shared.moved.notified() => {}
            }
            continue;
        }
        tracing::info!(track = %shared.track, %error, "a download failed");
        if matches!(error, ServerError::Conflict) {
            shared.state.lock().outdated = true;
            shared.cache.discard(shared.track, Some(&shared.data));
        }
        shared.save(&mut unsaved).await;
        running.fail(error);
        return;
    }
}
