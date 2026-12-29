//! Plays the queue: one task that owns every decision about what comes next.
//!
//! The engine is told about at most two tracks at a time, the one playing and
//! the one after it. When the engine reports that the second one has started,
//! the queue moves on. Nothing ever starts a track because another one ended,
//! which is what broke gapless playback in v1.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::Duration;

use lyre_engine::decode::DecodeError;
use lyre_engine::{
    DeviceError, DeviceId, DeviceInfo, Engine, EngineEvent, EntryId, MediaSource, OutputBackend,
    PlayState, Snapshot, TrackLoad,
};
use lyre_library::Library;
use lyre_model::{ItemId, Track};
use lyre_output::{Link, Route, RouteKind};
use lyre_server::cache::Canceller;
use lyre_server::{AudioCache, Client, RemoteFile, ServerError};
use lyre_signal::gain::{Loudness, gain_db};
use lyre_signal::{Fidelity, OutputPlan, SourceFormat};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::outbox::read;
use crate::queue::{Queue, Repeat, Row};
use crate::report::{ListenId, Moment, Report};
use crate::settings::Settings;

/// Leaves the old track sounding this long while a new one loads, so a cached
/// track replaces it without a hole.
const GRACE: Duration = Duration::from_millis(150);
/// Tracks that may fail in a row before playback stops trying.
const FAILURES: u32 = 5;
/// Rows kept across a restart, from a little before the current one.
const SAVED_ROWS: usize = 5000;
const SAVED_BEFORE: usize = 100;
const SAVED: &str = "queue";
/// Going back restarts the track when it has played longer than this.
const RESTART_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub enum Command {
    Play {
        tracks: Vec<ItemId>,
        start: usize,
        shuffle: Option<bool>,
    },
    PlayNext(Vec<ItemId>),
    Append(Vec<ItemId>),
    Pause,
    Resume,
    Toggle,
    Next,
    Previous,
    Jump(EntryId),
    Seek(Duration),
    Remove(Vec<EntryId>),
    Move {
        entry: EntryId,
        before: Option<EntryId>,
    },
    ClearUpcoming,
    Shuffle(bool),
    Repeat(Repeat),
    Configure(Box<Settings>),
    /// Ends the listen, saves the queue and answers.
    Close(std::sync::mpsc::Sender<()>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// Another track, or none.
    NowPlaying,
    State,
    Queue,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub row: EntryId,
    pub track: Track,
}

/// What a screen reads. The player is the only writer.
#[derive(Debug, Default)]
pub struct View {
    pub queue: Queue,
    pub now: Option<NowPlaying>,
    /// The engine's name for what is playing.
    pub play: Option<EntryId>,
    /// Set while the wanted track isn't in the engine yet.
    pub waiting: Option<Waiting>,
}

impl View {
    /// What the engine says about the track on screen. Its own idea of "now"
    /// can still be the track before: after a gapless join that is what the
    /// listener hears for as long as the device's latency lasts.
    pub fn snapshot(&self, engine: &Engine) -> Option<Snapshot> {
        self.play.and_then(|play| engine.snapshot_of(play))
    }

    fn turn(&mut self, from: PlayState, to: PlayState) {
        if let Some(waiting) = self.waiting.as_mut().filter(|w| w.state == from) {
            waiting.state = to;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waiting {
    pub at: Duration,
    pub state: PlayState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A lossless file, sample for sample, over a lossless link.
    BitExact,
    /// The same to the device; what follows it is unknown.
    BitExactToDevice,
    /// Lossless link and rate, with EQ, loudness or volume applied.
    Processed,
    /// The device can't carry the file's format.
    Converted,
    /// The file itself is lossy.
    LossySource,
    /// The last hop re-encodes the sound.
    LossyLink,
}

/// From the file to the ear, for the screen that shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalPath {
    pub source: SourceFormat,
    pub plan: OutputPlan,
    pub device: Option<DeviceInfo>,
    pub route: Option<Route>,
    pub verdict: Verdict,
}

impl SignalPath {
    pub fn new(source: SourceFormat, plan: OutputPlan, device: Option<DeviceInfo>) -> Self {
        let route = device.as_ref().map(lyre_output::route::classify);
        let link = route.as_ref().map_or(Link::Unknown, |r| r.link);
        // The worst thing that happens on the way is the one to name.
        let verdict = if source.bits.is_none() {
            Verdict::LossySource
        } else if link == Link::Lossy {
            Verdict::LossyLink
        } else {
            match (plan.fidelity, link) {
                (Fidelity::Resampled, _) => Verdict::Converted,
                (Fidelity::SameRate, _) => Verdict::Processed,
                (Fidelity::BitExact, Link::Lossless) => Verdict::BitExact,
                (Fidelity::BitExact, _) => Verdict::BitExactToDevice,
            }
        };
        Self {
            source,
            plan,
            device,
            route,
            verdict,
        }
    }
}

/// The device to use now: the chosen one while it is connected, otherwise the
/// headphones by their best route, otherwise whatever the system uses.
pub fn device_for(settings: &Settings, devices: &[DeviceInfo]) -> Option<DeviceInfo> {
    let chosen = settings
        .device
        .as_ref()
        .and_then(|id| devices.iter().find(|d| d.id.0 == *id));
    let headphones = || {
        lyre_output::route::preferred(devices).filter(|d| {
            matches!(
                lyre_output::route::classify(d).kind,
                RouteKind::HdbUsb | RouteKind::HdbDongle | RouteKind::HdbBluetooth
            )
        })
    };
    chosen.or_else(headphones).cloned()
}

#[derive(Debug)]
pub enum Msg {
    Command(Command),
    Engine(EngineEvent),
    Loaded {
        play: EntryId,
        result: Result<Box<Loaded>, LoadError>,
    },
    /// The grace period for this load is over.
    Slow(EntryId),
    DevicesChanged,
    /// Titles, favourites or anything else that is on screen may be different.
    LibraryChanged,
}

#[derive(Debug)]
pub struct Loaded {
    track: Track,
    file: File,
    gain_db: f32,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum LoadError {
    #[error("this track is no longer in the library")]
    Unknown,
    #[error(transparent)]
    Server(#[from] ServerError),
}

struct File(RemoteFile);

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("File")
    }
}

impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for File {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(pos)
    }
}

impl MediaSource for File {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.0.len())
    }
}

/// A track being fetched.
struct Loading {
    /// The engine's name for this play. Every load gets a new one, because a
    /// repeated row would otherwise have the same name twice.
    play: EntryId,
    row: EntryId,
    start: Duration,
    /// Set when this continues a listen under way, such as after a change of
    /// loudness.
    listen: Option<ListenId>,
    task: JoinHandle<()>,
}

/// A track the engine has.
struct Active {
    play: EntryId,
    row: EntryId,
    track: Track,
    listen: ListenId,
    /// The listen was reported. True from the beginning when this play only
    /// continues it.
    started: bool,
    cancel: Canceller,
}

pub struct Parts {
    pub backend: Arc<dyn OutputBackend>,
    pub library: Arc<Library>,
    pub client: Client,
    pub cache: Arc<AudioCache>,
    pub settings: Settings,
    pub reports: mpsc::UnboundedSender<Report>,
    pub notify: Arc<dyn Fn(Note) + Send + Sync>,
}

pub struct Player {
    parts: Parts,
    engine: Arc<Engine>,
    view: Arc<Mutex<View>>,
    to_self: mpsc::UnboundedSender<Msg>,
    last_play: u64,
    loading: Option<Loading>,
    current: Option<Active>,
    next_loading: Option<Loading>,
    next: Option<Active>,
    /// The follower that was last taken back. The device may have reached it
    /// before the engine heard.
    replaced: Option<Active>,
    /// A row that couldn't be prepared as the follower, so it isn't tried
    /// over and over.
    next_failed: Option<EntryId>,
    /// Which listen each recent play belongs to.
    listens: VecDeque<(EntryId, ListenId)>,
    /// The last play the engine was told to begin with.
    handed: Option<EntryId>,
    /// The device playback used last.
    device: Option<DeviceId>,
    paused: bool,
    failures: u32,
}

impl Player {
    pub fn new(
        parts: Parts,
        engine: Arc<Engine>,
        view: Arc<Mutex<View>>,
        to_self: mpsc::UnboundedSender<Msg>,
    ) -> Self {
        Self {
            parts,
            engine,
            view,
            to_self,
            last_play: 0,
            loading: None,
            current: None,
            next_loading: None,
            next: None,
            replaced: None,
            next_failed: None,
            listens: VecDeque::new(),
            handed: None,
            device: None,
            paused: false,
            failures: 0,
        }
    }

    pub async fn run(mut self, mut messages: mpsc::UnboundedReceiver<Msg>) {
        self.restore().await;
        self.follow_device().await;
        while let Some(message) = messages.recv().await {
            match message {
                Msg::Command(Command::Close(done)) => {
                    self.close().await;
                    let _ = done.send(());
                    return;
                }
                Msg::Command(command) => self.command(command).await,
                Msg::Engine(event) => self.engine_event(event).await,
                Msg::Loaded { play, result } => self.loaded(play, result).await,
                Msg::Slow(play) => {
                    if self.loading.as_ref().is_some_and(|l| l.play == play) {
                        self.silence();
                    }
                }
                Msg::DevicesChanged => self.follow_device().await,
                Msg::LibraryChanged => self.read_again().await,
            }
        }
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::Play {
                tracks,
                start,
                shuffle,
            } => {
                if tracks.is_empty() {
                    return;
                }
                {
                    let queue = &mut self.view.lock().queue;
                    if let Some(on) = shuffle {
                        queue.set_shuffle(on);
                    }
                    queue.replace(&tracks, start.min(tracks.len() - 1));
                }
                self.paused = false;
                self.failures = 0;
                self.begin(Duration::ZERO, None).await;
                self.queue_changed().await;
            }
            Command::PlayNext(tracks) => {
                self.edit(|q| q.play_next(&tracks)).await;
            }
            Command::Append(tracks) => {
                self.edit(|q| q.append(&tracks)).await;
            }
            Command::Remove(rows) => self.edit(|q| q.remove(&rows)).await,
            Command::Move { entry, before } => self.edit(|q| q.move_before(entry, before)).await,
            Command::ClearUpcoming => self.edit(Queue::clear_upcoming).await,
            Command::Shuffle(on) => self.edit(|q| q.set_shuffle(on)).await,
            Command::Repeat(repeat) => self.edit(|q| q.set_repeat(repeat)).await,
            Command::Pause => self.pause().await,
            Command::Resume => self.resume().await,
            Command::Toggle => {
                if self.paused || (self.current.is_none() && self.loading.is_none()) {
                    self.resume().await;
                } else {
                    self.pause().await;
                }
            }
            Command::Next => {
                let moved = self.view.lock().queue.skip_next().is_some();
                if moved {
                    self.go().await;
                }
            }
            Command::Previous => {
                if self.position() > RESTART_AFTER {
                    self.seek(Duration::ZERO);
                    return;
                }
                let moved = self.view.lock().queue.skip_previous().is_some();
                if moved {
                    self.go().await;
                } else {
                    self.seek(Duration::ZERO);
                }
            }
            Command::Jump(row) => {
                let moved = self.view.lock().queue.jump(row).is_some();
                if moved {
                    self.go().await;
                }
            }
            Command::Seek(to) => self.seek(to),
            Command::Configure(settings) => self.configure(*settings).await,
            Command::Close(_) => {}
        }
    }

    /// Plays the row the queue now points at, because the listener asked.
    async fn go(&mut self) {
        self.paused = false;
        self.failures = 0;
        self.begin(Duration::ZERO, None).await;
        self.queue_changed().await;
    }

    async fn edit(&mut self, change: impl FnOnce(&mut Queue)) {
        let first = {
            let queue = &mut self.view.lock().queue;
            let empty = queue.current().is_none();
            change(queue);
            empty && queue.current().is_some()
        };
        if first {
            // Something was added to an empty queue: show it, ready to play.
            self.show_current(Duration::ZERO, PlayState::Stopped).await;
        }
        self.queue_changed().await;
    }

    async fn queue_changed(&mut self) {
        self.prepare_next().await;
        self.note(Note::Queue);
        self.save(self.position()).await;
    }

    fn note(&self, note: Note) {
        (self.parts.notify)(note);
    }

    /// Of the track on screen.
    fn position(&self) -> Duration {
        let view = self.view.lock();
        view.waiting.map_or_else(
            || view.snapshot(&self.engine).unwrap_or_default().position,
            |waiting| waiting.at,
        )
    }

    /// The listen under way and how far it is. While another track loads, that
    /// is still the old one.
    fn listen(&self) -> Option<(ListenId, Duration)> {
        let waiting = match &self.loading {
            Some(loading) => {
                if let Some(listen) = loading.listen {
                    return Some((listen, loading.start));
                }
                None
            }
            None => self.view.lock().waiting.map(|w| w.at),
        };
        let current = self.current.as_ref().filter(|c| c.started)?;
        let heard = || Some(self.engine.snapshot_of(current.play)?.position);
        Some((current.listen, waiting.or_else(heard)?))
    }

    fn wanted_state(&self) -> PlayState {
        if self.paused {
            PlayState::Paused
        } else {
            PlayState::Buffering
        }
    }

    // Loading

    fn new_play(&mut self) -> EntryId {
        self.last_play += 1;
        EntryId(self.last_play)
    }

    /// Puts the queue's current track on screen without playing it.
    async fn show_current(&mut self, at: Duration, state: PlayState) {
        let row = self.view.lock().queue.current().cloned();
        let now = match row {
            Some(row) => self.track(row.track).await.map(|track| NowPlaying {
                row: row.entry,
                track,
            }),
            None => None,
        };
        {
            let mut view = self.view.lock();
            view.waiting = now.is_some().then_some(Waiting { at, state });
            view.now = now;
        }
        self.note(Note::NowPlaying);
        self.note(Note::State);
    }

    async fn track(&self, id: ItemId) -> Option<Track> {
        read(&self.parts.library, move |l| l.track(id))
            .await
            .flatten()
    }

    /// Starts the queue's current track at `start`.
    async fn begin(&mut self, start: Duration, listen: Option<ListenId>) {
        self.drop_loading();
        self.drop_next();
        let Some(row) = self.view.lock().queue.current().cloned() else {
            self.halt().await;
            return;
        };
        self.show_current(start, self.wanted_state()).await;
        let loading = self.load(&row, start, listen);
        if self.current.is_some() {
            let (to_self, play) = (self.to_self.clone(), loading.play);
            tokio::spawn(async move {
                tokio::time::sleep(GRACE).await;
                let _ = to_self.send(Msg::Slow(play));
            });
        }
        self.loading = Some(loading);
    }

    fn load(&mut self, row: &Row, start: Duration, listen: Option<ListenId>) -> Loading {
        let play = self.new_play();
        let id = row.track;
        let library = self.parts.library.clone();
        let client = self.parts.client.clone();
        let cache = self.parts.cache.clone();
        let loudness = self.parts.settings.loudness();
        let to_self = self.to_self.clone();
        let task = tokio::spawn(async move {
            let result = async {
                let track = read(&library, move |l| l.track(id))
                    .await
                    .flatten()
                    .ok_or(LoadError::Unknown)?;
                let album = match (loudness, track.album_id) {
                    (Loudness::Album, Some(album)) => {
                        read(&library, move |l| l.album_gain_db(album))
                            .await
                            .flatten()
                    }
                    _ => None,
                };
                let gain_db = gain_db(loudness, track.gain_db, album);
                let file = File(cache.file(&client, id).await?);
                Ok(Box::new(Loaded {
                    track,
                    file,
                    gain_db,
                }))
            }
            .await;
            let _ = to_self.send(Msg::Loaded { play, result });
        });
        Loading {
            play,
            row: row.entry,
            start,
            listen,
            task,
        }
    }

    fn drop_loading(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.task.abort();
            if let Some(listen) = loading.listen {
                let position = loading.start;
                self.report(listen, Moment::Stopped { position });
            }
        }
    }

    fn drop_next(&mut self) {
        if let Some(loading) = self.next_loading.take() {
            loading.task.abort();
        }
        if let Some(next) = self.next.take() {
            self.engine.set_next(None);
            self.replaced = Some(next);
        }
        self.next_failed = None;
    }

    /// Makes the engine's follower match the queue.
    async fn prepare_next(&mut self) {
        if self.current.is_none() || self.loading.is_some() {
            // `hand_over` calls this again.
            return;
        }
        let upcoming = self.view.lock().queue.upcoming().cloned();
        let Some(row) = upcoming else {
            self.drop_next();
            return;
        };
        let ready = self
            .next
            .as_ref()
            .map(|n| n.row)
            .or(self.next_loading.as_ref().map(|l| l.row));
        if ready == Some(row.entry) || self.next_failed == Some(row.entry) {
            return;
        }
        self.drop_next();
        self.next_loading = Some(self.load(&row, Duration::ZERO, None));
    }

    async fn loaded(&mut self, play: EntryId, result: Result<Box<Loaded>, LoadError>) {
        if self.loading.as_ref().is_some_and(|l| l.play == play) {
            let Some(loading) = self.loading.take() else {
                return;
            };
            match result {
                Ok(loaded) => self.hand_over(loading, *loaded).await,
                Err(error) => self.failed(&loading, &error).await,
            }
        } else if self.next_loading.as_ref().is_some_and(|l| l.play == play) {
            let Some(loading) = self.next_loading.take() else {
                return;
            };
            match result {
                Ok(loaded) => {
                    let fade_in = self.fade_into(&loaded.track);
                    let (active, load) = self.activate(loading, *loaded, fade_in);
                    self.engine.set_next(Some(load));
                    self.next = Some(active);
                }
                Err(error) => {
                    tracing::info!(%error, "the next track isn't ready");
                    self.next_failed = Some(loading.row);
                }
            }
        }
    }

    /// Albums stay gapless even with crossfade on.
    fn fade_into(&self, next: &Track) -> Duration {
        let same_album = self
            .current
            .as_ref()
            .is_some_and(|c| c.track.album_id.is_some() && c.track.album_id == next.album_id);
        if same_album {
            Duration::ZERO
        } else {
            Duration::from_millis(self.parts.settings.crossfade_ms.into())
        }
    }

    fn activate(
        &mut self,
        loading: Loading,
        loaded: Loaded,
        fade_in: Duration,
    ) -> (Active, TrackLoad) {
        let Loaded {
            track,
            file,
            gain_db,
        } = loaded;
        let listen = loading.listen.unwrap_or(ListenId(loading.play.0));
        self.listens.push_back((loading.play, listen));
        if self.listens.len() > 16 {
            let current = self.current.as_ref().map(|c| c.play);
            let old = self.listens.iter().position(|(p, _)| Some(*p) != current);
            old.and_then(|i| self.listens.remove(i));
        }
        let cancel = file.0.canceller();
        let load = TrackLoad {
            entry: loading.play,
            source: Box::new(file),
            extension: track.format.as_ref().map(|f| f.container.clone()),
            gain_db,
            start: loading.start,
            fade_in,
        };
        let active = Active {
            play: loading.play,
            row: loading.row,
            track,
            listen,
            started: loading.listen.is_some(),
            cancel,
        };
        (active, load)
    }

    async fn hand_over(&mut self, loading: Loading, loaded: Loaded) {
        let (start, play) = (loading.start, loading.play);
        let (active, load) = self.activate(loading, loaded, Duration::ZERO);
        self.engine.play(load);
        if self.paused {
            self.engine.pause();
        }
        self.handed = Some(play);
        // The worker may be blocked reading the old file. The new order is
        // already waiting for it, so the read's failure is never seen as one.
        if let Some(old) = self.current.replace(active) {
            old.cancel.cancel();
        }
        if let Some(old) = self.replaced.take() {
            old.cancel.cancel();
        }
        {
            let mut view = self.view.lock();
            view.play = Some(play);
            view.waiting = Some(Waiting {
                at: start,
                state: self.wanted_state(),
            });
        }
        self.prepare_next().await;
    }

    // Engine events

    async fn engine_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Started { entry, .. } => self.started(entry).await,
            EngineEvent::Ended {
                entry, position, ..
            } => self.ended(entry, position),
            EngineEvent::NextNeeded { .. } => {
                // If it couldn't be fetched before, there is time for one more
                // try.
                self.next_failed = None;
                self.prepare_next().await;
            }
            EngineEvent::StateChanged(state) => {
                let ours = |c: &Active| self.engine.snapshot_of(c.play).is_some();
                if state == PlayState::Playing
                    && self.loading.is_none()
                    && self.current.as_ref().is_some_and(ours)
                {
                    self.view.lock().waiting = None;
                }
                self.note(Note::State);
            }
            EngineEvent::TrackFailed {
                entry,
                position,
                error,
            } => self.track_failed(entry, position, &error).await,
            EngineEvent::DeviceFailed(error) => self.device_failed(&error).await,
            EngineEvent::Idle { since } => {
                // Without a current track, playback was stopped on purpose.
                let ours = self.handed == Some(since) && self.current.is_some();
                if ours && self.loading.is_none() {
                    self.after_idle().await;
                }
            }
        }
    }

    async fn started(&mut self, play: EntryId) {
        if self.current.as_ref().is_none_or(|c| c.play != play) {
            let next = self.next.take_if(|n| n.play == play);
            let Some(follower) = next.or_else(|| self.replaced.take_if(|r| r.play == play)) else {
                return;
            };
            let row = follower.row;
            if let Some(old) = self.current.replace(follower) {
                old.cancel.cancel();
            }
            if self.loading.is_none() && !self.follow(row) {
                // The row was removed just as it began.
                let moved = self.view.lock().queue.skip_next().is_some();
                if moved {
                    self.begin(Duration::ZERO, None).await;
                } else {
                    self.halt().await;
                }
                self.note(Note::Queue);
                return;
            }
        }
        if self.loading.is_some() {
            // Something else was chosen since, and this one is about to go.
            return;
        }
        self.failures = 0;
        if let Some(current) = &mut self.current {
            let first = !std::mem::replace(&mut current.started, true);
            let (listen, track) = (current.listen, current.track.clone());
            let row = current.row;
            {
                let mut view = self.view.lock();
                view.play = Some(play);
                view.now = Some(NowPlaying {
                    row,
                    track: track.clone(),
                });
                view.waiting = None;
            }
            if first {
                let (track, position) = (track.id, self.position());
                self.report(listen, Moment::Started { track, position });
                if self.paused {
                    self.report(listen, Moment::Paused { position });
                }
            }
        }
        self.note(Note::NowPlaying);
        self.note(Note::State);
        self.queue_changed().await;
    }

    /// Moves the queue to `row`, which is normally the next one. False when it
    /// is no longer there.
    fn follow(&self, row: EntryId) -> bool {
        let queue = &mut self.view.lock().queue;
        if queue.upcoming().is_some_and(|r| r.entry == row) {
            queue.advance();
            return true;
        }
        queue.jump(row).is_some()
    }

    fn ended(&self, play: EntryId, position: Duration) {
        let Some(&(_, listen)) = self.listens.iter().find(|(p, _)| *p == play) else {
            return;
        };
        let current = self.current.as_ref().filter(|c| c.play != play);
        let goes_on = current.is_some_and(|c| c.listen == listen)
            || self
                .loading
                .as_ref()
                .is_some_and(|l| l.listen == Some(listen));
        if !goes_on {
            self.report(listen, Moment::Stopped { position });
        }
    }

    fn report(&self, listen: ListenId, moment: Moment) {
        let _ = self.parts.reports.send(Report::now(listen, moment));
    }

    /// The engine has nothing left to play. Usually that is the end of the
    /// queue; sometimes the next track is late or was refused.
    async fn after_idle(&mut self) {
        self.current = None;
        let next = {
            let queue = &mut self.view.lock().queue;
            let next = queue.upcoming().map(|row| row.entry);
            queue.advance();
            if queue.current().is_none() {
                // The last row was removed while it played.
                queue.skip_previous();
            }
            next
        };
        let coming = self.next_loading.take_if(|l| Some(l.row) == next);
        if coming.is_some() {
            // It is late. From now on it is the one that is wanted.
            self.loading = coming;
            self.show_current(Duration::ZERO, self.wanted_state()).await;
        } else if next.is_some() {
            self.begin(Duration::ZERO, None).await;
        } else {
            self.halt().await;
        }
        self.queue_changed().await;
    }

    async fn track_failed(&mut self, play: EntryId, position: Duration, error: &DecodeError) {
        if let Some(next) = self.next.take_if(|n| n.play == play) {
            self.next_failed = Some(next.row);
            return;
        }
        let Some(current) = self.current.take_if(|c| c.play == play) else {
            return;
        };
        if self.loading.is_some() {
            // Something else was chosen since.
            return;
        }
        self.note(Note::Failed(format!("“{}”: {error}", current.track.title)));
        if matches!(error, DecodeError::Io(_)) {
            // The connection is gone, so the next track would fail too. Stay
            // here, ready to go on.
            self.paused = true;
            self.silence();
            self.show_current(position, PlayState::Paused).await;
            self.save(position).await;
        } else if self.next.is_some() && self.failures + 1 < FAILURES {
            // The engine goes on into the next track by itself. `Started`
            // follows, or `Idle` if that one fails as well.
            self.failures += 1;
            self.current = Some(current);
        } else {
            self.skip_failed().await;
        }
    }

    /// The wanted track couldn't be fetched.
    async fn failed(&mut self, loading: &Loading, error: &LoadError) {
        let position = loading.start;
        if let Some(listen) = loading.listen {
            self.report(listen, Moment::Stopped { position });
        }
        let title = self.view.lock().now.as_ref().map(|n| n.track.title.clone());
        self.note(Note::Failed(match title {
            Some(title) => format!("“{title}”: {error}"),
            None => error.to_string(),
        }));
        match error {
            LoadError::Unknown
            | LoadError::Server(ServerError::NotFound | ServerError::Forbidden) => {
                self.skip_failed().await;
            }
            LoadError::Server(_) => {
                self.silence();
                self.paused = true;
                self.show_current(position, PlayState::Paused).await;
            }
        }
    }

    async fn skip_failed(&mut self) {
        self.failures += 1;
        let moved = self.failures < FAILURES && self.view.lock().queue.skip_next().is_some();
        if moved {
            self.begin(Duration::ZERO, None).await;
            self.queue_changed().await;
        } else {
            self.halt().await;
        }
    }

    async fn device_failed(&mut self, error: &DeviceError) {
        self.note(Note::Failed(error.to_string()));
        // Losing the headphones must never move the music to the speakers.
        self.pause().await;
    }

    /// Reads the tracks in use from the library again, so that a heart or a
    /// title changed since is right on screen.
    async fn read_again(&mut self) {
        let shown = self.view.lock().now.as_ref().map(|n| n.track.id);
        if let Some(track) = self.reread(shown).await {
            let mut view = self.view.lock();
            let now = view.now.as_mut().filter(|n| n.track.id == track.id);
            let changed = now.is_some_and(|now| {
                let changed = now.track != track;
                now.track = track;
                changed
            });
            drop(view);
            if changed {
                self.note(Note::NowPlaying);
            }
        }
        // The next one goes on screen without another look at the library.
        let next = self.reread(self.next.as_ref().map(|n| n.track.id)).await;
        if let (Some(next), Some(track)) = (&mut self.next, next) {
            next.track = track;
        }
    }

    async fn reread(&self, id: Option<ItemId>) -> Option<Track> {
        self.track(id?).await
    }

    // Transport

    async fn pause(&mut self) {
        if std::mem::replace(&mut self.paused, true) {
            return;
        }
        self.engine.pause();
        if let Some((listen, position)) = self.listen() {
            self.report(listen, Moment::Paused { position });
        }
        let position = self.position();
        self.view
            .lock()
            .turn(PlayState::Buffering, PlayState::Paused);
        self.note(Note::State);
        self.save(position).await;
    }

    async fn resume(&mut self) {
        let was_paused = std::mem::replace(&mut self.paused, false);
        self.view
            .lock()
            .turn(PlayState::Paused, PlayState::Buffering);
        if was_paused && let Some((listen, position)) = self.listen() {
            self.report(listen, Moment::Resumed { position });
        }
        if self.loading.is_none() {
            if self.current.is_none() {
                // Stopped at the end, after a failure, or just started up.
                let at = self.view.lock().waiting.map_or(Duration::ZERO, |w| w.at);
                self.failures = 0;
                self.begin(at, None).await;
                return;
            }
            self.engine.resume();
        }
        self.note(Note::State);
    }

    fn seek(&mut self, to: Duration) {
        let listen = self.listen();
        let listen = match &mut self.loading {
            Some(loading) => {
                loading.start = to;
                // Otherwise it belongs to the track that is on its way out.
                listen.filter(|_| loading.listen.is_some())
            }
            None => {
                if self.current.is_some() {
                    self.engine.seek(to);
                }
                listen
            }
        };
        {
            let mut view = self.view.lock();
            let state = PlayState::Paused;
            match &mut view.waiting {
                Some(waiting) => waiting.at = to,
                // The engine gets there a moment later and has no reason to
                // say so.
                None if self.paused => view.waiting = Some(Waiting { at: to, state }),
                None => {}
            }
        }
        if let Some((listen, from)) = listen {
            self.report(listen, Moment::Seeked { from, to });
        }
        self.note(Note::State);
    }

    /// Stops the sound, keeping the queue where it is.
    fn silence(&mut self) {
        self.drop_next();
        self.engine.stop();
        self.view.lock().play = None;
        for old in [self.current.take(), self.replaced.take()]
            .into_iter()
            .flatten()
        {
            old.cancel.cancel();
        }
    }

    async fn halt(&mut self) {
        self.silence();
        self.show_current(Duration::ZERO, PlayState::Stopped).await;
    }

    // Settings and devices

    async fn configure(&mut self, settings: Settings) {
        let old = std::mem::replace(&mut self.parts.settings, settings);
        self.follow_device().await;
        let new = &self.parts.settings;
        if old.loudness != new.loudness {
            // The gain is part of a load, so what plays is loaded again.
            if let Some(loading) = self.loading.take() {
                loading.task.abort();
                self.begin(loading.start, loading.listen).await;
            } else if let Some(current) = &self.current {
                let listen = current.started.then_some(current.listen);
                self.begin(self.position(), listen).await;
            }
        } else if old.crossfade_ms != new.crossfade_ms {
            self.drop_next();
            self.prepare_next().await;
        }
    }

    async fn follow_device(&mut self) {
        let backend = self.parts.backend.clone();
        let found = tokio::task::spawn_blocking(move || {
            let default = backend.default_device().ok().flatten();
            backend.devices().map(|devices| (devices, default))
        });
        let mut config = self.parts.settings.engine_config();
        match found.await {
            Ok(Ok((devices, default))) => {
                config.device = device_for(&self.parts.settings, &devices).map(|d| d.id);
                let used = config.device.clone().or(default);
                let old = std::mem::replace(&mut self.device, used);
                let lost = old.is_some_and(|old| devices.iter().all(|d| d.id != old));
                if lost && config.device.is_none() {
                    // The engine says so itself while it has the device open.
                    // Between two tracks it hasn't.
                    let playing = self.loading.is_some() || self.current.is_some();
                    if playing {
                        self.pause().await;
                    }
                }
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "can't list output devices");
                config.device.clone_from(&self.device);
            }
            Err(_) => config.device.clone_from(&self.device),
        }
        self.engine.configure(config);
        self.note(Note::State);
    }

    // Across restarts

    async fn save(&self, position: Duration) {
        let saved = {
            let view = self.view.lock();
            let (rows, current) = view.queue.rows();
            // A removed row that still plays has no index and isn't kept.
            let next = || {
                let next = view.queue.upcoming()?.entry;
                rows.iter().position(|row| row.entry == next)
            };
            let (current, position) = match current {
                Some(current) => (current, position),
                None => {
                    let last = rows.len().saturating_sub(1);
                    (next().unwrap_or(last), Duration::ZERO)
                }
            };
            let first = current.saturating_sub(SAVED_BEFORE);
            let rows = &rows[first..rows.len().min(first + SAVED_ROWS)];
            Saved {
                tracks: rows.iter().map(|r| r.track).collect(),
                current: current - first,
                position_ms: u64::try_from(position.as_millis()).unwrap_or(0),
                repeat: view.queue.repeat(),
                original: view.queue.unshuffled(rows),
            }
        };
        let Ok(text) = serde_json::to_string(&saved) else {
            return;
        };
        read(&self.parts.library, move |l| l.set_state(SAVED, &text)).await;
    }

    async fn restore(&mut self) {
        let text = read(&self.parts.library, |l| l.state(SAVED))
            .await
            .flatten();
        let Some(saved) = text.and_then(|t| serde_json::from_str::<Saved>(&t).ok()) else {
            return;
        };
        {
            let queue = &mut self.view.lock().queue;
            queue.set_repeat(saved.repeat);
            queue.restore(&saved.tracks, saved.current, saved.original.as_deref());
        }
        if saved.tracks.is_empty() {
            return;
        }
        self.paused = true;
        self.show_current(Duration::from_millis(saved.position_ms), PlayState::Paused)
            .await;
        self.note(Note::Queue);
    }

    async fn close(&mut self) {
        self.save(self.position()).await;
        if let Some((listen, position)) = self.listen() {
            self.report(listen, Moment::Stopped { position });
        }
        self.drop_loading();
        self.silence();
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    tracks: Vec<ItemId>,
    current: usize,
    position_ms: u64,
    repeat: Repeat,
    /// While shuffle is on, the order to restore, as indexes into `tracks`.
    #[serde(default)]
    original: Option<Vec<usize>>,
}
