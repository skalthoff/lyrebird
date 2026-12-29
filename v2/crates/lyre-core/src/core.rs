//! The one object an app holds.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lyre_engine::{DeviceInfo, Engine, OutputBackend, PlayState, Snapshot};
use lyre_library::{Changed, Filter, Library, LibraryError, Query, Sort};
use lyre_model::{ItemId, Track, UserData};
use lyre_server::{Account, AudioCache, Client, Credentials, ServerError, Socket};
use parking_lot::{Mutex, RwLock};
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

use crate::outbox::{self, Confirmed, Pending};
use crate::player::{self, Command, Msg, NowPlaying, Parts, Player, SignalPath, View};
use crate::queue::{Repeat, Row};
use crate::report;
use crate::settings::Settings;
use crate::sync::{self, Sync, SyncPhase, Wake};

pub struct CoreConfig {
    /// Library, settings and the queue. Kept.
    pub data_dir: PathBuf,
    /// Audio files. The system may delete them.
    pub cache_dir: PathBuf,
    pub cache_bytes: u64,
    pub credentials: Credentials,
    pub backend: Arc<dyn OutputBackend>,
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("sign in first")]
    SignedOut,
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error(transparent)]
    Library(#[from] LibraryError),
    #[error("that track isn't in the list any more")]
    Gone,
    #[error("Lyrebird's files can't be used: {0}")]
    Files(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, CoreError>;

/// Something a screen may have to redraw. Events carry no state: read it from
/// the core, so a late event can't show something old.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    NowPlaying,
    PlayState,
    Queue,
    Library(Changed),
    UserData,
    Sync(SyncPhase),
    Devices,
    /// Worth telling the listener once.
    Failed(String),
}

pub trait Observer: Send + std::marker::Sync {
    /// Called on the core's own threads. Must return quickly.
    fn event(&self, event: Event);
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playback {
    pub now: Option<NowPlaying>,
    pub state: PlayState,
    pub position: Duration,
    pub duration: Duration,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub underruns: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueuePage {
    pub rows: Vec<(Row, Option<Track>)>,
    pub current: Option<usize>,
    pub total: usize,
}

/// Something that can be played as a whole. Naming a list instead of its ids
/// keeps "play everything" independent of what a screen has loaded.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Tracks(Vec<ItemId>),
    Library(Query),
    Album(ItemId),
    Artist(ItemId),
    Playlist(ItemId),
    /// Tracks the server picks to go with this item. Different every time.
    Mix(ItemId),
}

const MIX: u32 = 200;

struct Session {
    client: Client,
    library: Arc<Library>,
    cache: Arc<AudioCache>,
    engine: Arc<Engine>,
    view: Arc<Mutex<View>>,
    player: mpsc::UnboundedSender<Msg>,
    sync: mpsc::UnboundedSender<Wake>,
    outbox: Arc<Notify>,
    phase: Arc<Mutex<SyncPhase>>,
    reporter: Mutex<Option<JoinHandle<()>>>,
    tasks: Vec<JoinHandle<()>>,
    _socket: Socket,
}

impl Drop for Session {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

pub struct Core {
    config: CoreConfig,
    settings: Mutex<Settings>,
    session: RwLock<Option<Arc<Session>>>,
    observer: Arc<dyn Observer>,
    runtime: Option<Runtime>,
    /// Counts what was asked to play, so a slow answer can't replace something
    /// chosen after it.
    asked: AtomicU64,
}

impl Core {
    pub fn new(config: CoreConfig, observer: Arc<dyn Observer>) -> Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        std::fs::create_dir_all(&config.cache_dir)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lyrebird")
            .enable_all()
            .build()?;
        let settings = Mutex::new(Settings::load(&config.data_dir));
        Ok(Self {
            config,
            settings,
            session: RwLock::new(None),
            observer,
            runtime: Some(runtime),
            asked: AtomicU64::new(0),
        })
    }

    pub fn handle(&self) -> Handle {
        self.runtime
            .as_ref()
            .map(Runtime::handle)
            .cloned()
            .unwrap_or_else(Handle::current)
    }

    // Signing in

    /// Finds the server and signs in. Keep the account in the Keychain and
    /// give it to `open` from then on.
    pub async fn sign_in(&self, address: &str, user: &str, password: &str) -> Result<Account> {
        let credentials = &self.config.credentials;
        let (url, _) = Client::discover(address, credentials).await?;
        Ok(Client::sign_in(&url, user, password, credentials).await?)
    }

    /// Opens the account's library and starts keeping it fresh. Works without
    /// a connection.
    pub fn open(&self, account: Account) -> Result<()> {
        self.close();
        let handle = self.handle();
        // Tasks, timers and the socket belong to the core's own runtime.
        let _inside = handle.enter();
        let client = Client::new(account, self.config.credentials.clone())?;
        let account = client.account();
        let folder = format!("{}-{}", safe(&account.server_id), account.user_id);
        let folder = self.config.data_dir.join(folder);
        std::fs::create_dir_all(&folder)?;
        let library = Arc::new(Library::open(&folder.join("library.db"))?);
        let audio = self.config.cache_dir.join(safe(&account.server_id));
        std::fs::create_dir_all(&audio)?;
        let cache = AudioCache::open(&audio, self.config.cache_bytes, handle.clone())?;

        let mut tasks = Vec::new();
        let outbox = Arc::new(Notify::new());
        let confirmed = Confirmed::default();
        tasks.push(handle.spawn(outbox::run(
            library.clone(),
            client.clone(),
            outbox.clone(),
            confirmed.clone(),
        )));

        let (to_player, player_messages) = mpsc::unbounded_channel();
        let engine = Arc::new(Engine::new(
            self.config.backend.clone(),
            self.settings.lock().engine_config(),
            Box::new({
                let to_player = to_player.clone();
                move |event| drop(to_player.send(Msg::Engine(event)))
            }),
        ));
        let view = Arc::new(Mutex::new(View::default()));
        let (reports, report_messages) = mpsc::unbounded_channel();
        let reporter = handle.spawn(report::run(
            report_messages,
            client.clone(),
            library.clone(),
            outbox.clone(),
            {
                let (engine, view) = (engine.clone(), view.clone());
                move || Some(view.lock().snapshot(&engine)?.position)
            },
        ));
        let parts = Parts {
            backend: self.config.backend.clone(),
            library: library.clone(),
            client: client.clone(),
            cache: cache.clone(),
            settings: self.settings.lock().clone(),
            reports,
            notify: {
                let observer = self.observer.clone();
                Arc::new(move |note| {
                    observer.event(match note {
                        player::Note::NowPlaying => Event::NowPlaying,
                        player::Note::State => Event::PlayState,
                        player::Note::Queue => Event::Queue,
                        player::Note::Failed(what) => Event::Failed(what),
                    });
                })
            },
        };
        let player = Player::new(parts, engine.clone(), view.clone(), to_player.clone());
        tasks.push(handle.spawn(player.run(player_messages)));
        self.config.backend.on_event(Box::new({
            // Weak, because the backend outlives this session.
            let to_player = to_player.downgrade();
            let observer = self.observer.clone();
            move |_| {
                if let Some(to_player) = to_player.upgrade() {
                    let _ = to_player.send(Msg::DevicesChanged);
                    observer.event(Event::Devices);
                }
            }
        }));

        let phase = Arc::new(Mutex::new(SyncPhase::Checking));
        let (to_sync, sync_messages) = mpsc::unbounded_channel();
        let sync = Sync {
            client: client.clone(),
            library: library.clone(),
            cache: cache.clone(),
            confirmed,
            notify: {
                let (observer, phase) = (self.observer.clone(), phase.clone());
                let to_player = to_player.clone();
                move |note| {
                    if !matches!(note, sync::Note::Phase(_)) {
                        let _ = to_player.send(Msg::LibraryChanged);
                    }
                    observer.event(match note {
                        sync::Note::Phase(now) => {
                            *phase.lock() = now.clone();
                            Event::Sync(now)
                        }
                        sync::Note::Changed(changed) => Event::Library(changed),
                        sync::Note::UserData => Event::UserData,
                    });
                }
            },
        };
        tasks.push(handle.spawn(sync.run(sync_messages)));
        let socket = Socket::connect(
            client.clone(),
            Box::new({
                let (to_sync, outbox) = (to_sync.clone(), outbox.clone());
                move |event| {
                    if event == lyre_server::SocketEvent::Connected {
                        outbox.notify_one();
                    }
                    let _ = to_sync.send(Wake::Socket(event));
                }
            }),
        );
        *self.session.write() = Some(Arc::new(Session {
            client,
            library,
            cache,
            engine,
            view,
            player: to_player,
            sync: to_sync,
            outbox,
            phase,
            reporter: Mutex::new(Some(reporter)),
            tasks,
            _socket: socket,
        }));
        Ok(())
    }

    /// Stops playback, saves the queue and gives the last listen a moment to
    /// be reported. Call before the app quits; not from an async task.
    pub fn close(&self) {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let Some(session) = self.session.write().take() else {
            return;
        };
        let (done, wait) = std::sync::mpsc::channel();
        if session
            .player
            .send(Msg::Command(Command::Close(done)))
            .is_ok()
        {
            let _ = wait.recv_timeout(Duration::from_secs(2));
        }
        // The player's end closed the reports' channel, so this ends by itself.
        if let Some(reporter) = session.reporter.lock().take() {
            let abort = reporter.abort_handle();
            let (done, wait) = std::sync::mpsc::channel();
            self.handle().spawn(async move {
                let _ = reporter.await;
                let _ = done.send(());
            });
            if wait.recv_timeout(Duration::from_secs(2)).is_err() {
                abort.abort();
            }
        }
    }

    /// Ends the sign-in on the server too. The local library stays, so signing
    /// in again doesn't import everything again.
    pub async fn sign_out(self: &Arc<Self>) -> Result<()> {
        let client = self.session()?.client.clone();
        let core = self.clone();
        let _ = self.handle().spawn_blocking(move || core.close()).await;
        Ok(client.sign_out().await?)
    }

    fn session(&self) -> Result<Arc<Session>> {
        self.session.read().clone().ok_or(CoreError::SignedOut)
    }

    pub fn library(&self) -> Result<Arc<Library>> {
        Ok(self.session()?.library.clone())
    }

    pub fn client(&self) -> Result<Client> {
        Ok(self.session()?.client.clone())
    }

    pub fn cache(&self) -> Result<Arc<AudioCache>> {
        Ok(self.session()?.cache.clone())
    }

    pub fn sync_phase(&self) -> SyncPhase {
        self.session()
            .map_or(SyncPhase::SignedOut, |s| s.phase.lock().clone())
    }

    pub fn refresh(&self) -> Result<()> {
        let _ = self.session()?.sync.send(Wake::Refresh);
        Ok(())
    }

    // Playback

    pub async fn resolve(&self, source: Source) -> Result<Vec<ItemId>> {
        let session = self.session()?;
        if let Source::Mix(seed) = source {
            let tracks = session.client.instant_mix(seed, MIX).await?;
            return Ok(tracks.into_iter().map(|t| t.id).collect());
        }
        let library = session.library.clone();
        let read = move || {
            let ids = |tracks: Vec<Track>| tracks.into_iter().map(|t| t.id).collect();
            match source {
                Source::Tracks(tracks) => Ok(tracks),
                Source::Library(query) => library.track_ids(&query),
                Source::Album(id) => library.album_tracks(id).map(ids),
                Source::Artist(id) => library.track_ids(&Query {
                    sort: Sort::Artist,
                    descending: false,
                    filter: Filter {
                        artist: Some(id),
                        ..Filter::default()
                    },
                }),
                Source::Playlist(id) => Ok(library
                    .playlist_entries(id)?
                    .into_iter()
                    .map(|(entry, _)| entry.track_id)
                    .collect()),
                Source::Mix(_) => Ok(Vec::new()),
            }
        };
        let done = self.handle().spawn_blocking(read).await;
        Ok(done.map_err(std::io::Error::other)??)
    }

    /// Plays everything in `source`, from position `start` on. `track` is what
    /// the listener saw there; the list may have changed since it was drawn.
    /// Does nothing if something else was asked for before the list was read.
    pub async fn play(
        &self,
        source: Source,
        start: usize,
        track: Option<ItemId>,
        shuffle: Option<bool>,
    ) -> Result<()> {
        let asked = self.asked.fetch_add(1, Ordering::Relaxed) + 1;
        let tracks = self.resolve(source).await?;
        let start = match track {
            Some(track) => (0..tracks.len())
                .filter(|&i| tracks[i] == track)
                .min_by_key(|i| i.abs_diff(start))
                .ok_or(CoreError::Gone)?,
            None => start,
        };
        if self.asked.load(Ordering::Relaxed) != asked {
            return Ok(());
        }
        self.command(Command::Play {
            tracks,
            start,
            shuffle,
        })
    }

    pub fn command(&self, command: Command) -> Result<()> {
        let _ = self.session()?.player.send(Msg::Command(command));
        Ok(())
    }

    /// Cheap enough to call for every frame drawn.
    pub fn playback(&self) -> Option<Playback> {
        let session = self.session().ok()?;
        let view = session.view.lock();
        let mut snapshot = view.snapshot(&session.engine).unwrap_or_else(|| Snapshot {
            state: session.engine.snapshot().state,
            ..Snapshot::default()
        });
        if view.play.is_some() && snapshot.state == PlayState::Stopped {
            // One track is over, and the player hasn't said yet what follows.
            snapshot.state = PlayState::Buffering;
        }
        let listed = view.now.as_ref().map_or(Duration::ZERO, |n| {
            Duration::from_millis(n.track.duration_ms)
        });
        let (state, position, duration) = match view.waiting {
            Some(waiting) => (waiting.state, waiting.at, listed),
            None => (
                snapshot.state,
                snapshot.position,
                snapshot.duration.unwrap_or(listed),
            ),
        };
        Some(Playback {
            now: view.now.clone(),
            state,
            position,
            duration,
            shuffle: view.queue.shuffle(),
            repeat: view.queue.repeat(),
            underruns: snapshot.underruns,
        })
    }

    /// Blocking: reads the library.
    pub fn queue(&self, offset: usize, limit: usize) -> Result<QueuePage> {
        let session = self.session()?;
        let (rows, current, total) = {
            let view = session.view.lock();
            let (rows, current) = view.queue.rows();
            let page: Vec<Row> = rows.iter().skip(offset).take(limit).cloned().collect();
            (page, current, rows.len())
        };
        let ids: Vec<ItemId> = rows.iter().map(|r| r.track).collect();
        let tracks = session.library.tracks_by_id(&ids)?;
        let by_id: std::collections::HashMap<ItemId, Track> =
            tracks.into_iter().map(|t| (t.id, t)).collect();
        let rows = rows
            .into_iter()
            .map(|row| {
                let track = by_id.get(&row.track).cloned();
                (row, track)
            })
            .collect();
        Ok(QueuePage {
            rows,
            current,
            total,
        })
    }

    /// None while nothing is playing. Blocking: asks the system for devices.
    pub fn signal_path(&self) -> Option<SignalPath> {
        let session = self.session().ok()?;
        let snapshot = session.view.lock().snapshot(&session.engine)?;
        let (source, plan) = (snapshot.source?, snapshot.plan?);
        Some(SignalPath::new(source, plan, self.active_device()))
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.config.backend.devices().unwrap_or_default()
    }

    /// The device playback uses or would use.
    pub fn active_device(&self) -> Option<DeviceInfo> {
        let devices = self.devices();
        player::device_for(&self.settings.lock(), &devices).or_else(|| {
            let default = self.config.backend.default_device().ok().flatten()?;
            devices.into_iter().find(|d| d.id == default)
        })
    }

    // Settings

    pub fn settings(&self) -> Settings {
        self.settings.lock().clone()
    }

    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        *self.settings.lock() = settings.clone();
        if let Ok(session) = self.session() {
            let settings = Box::new(settings.clone());
            let _ = session
                .player
                .send(Msg::Command(Command::Configure(settings)));
        }
        // They work even if they can't be kept.
        Ok(settings.save(&self.config.data_dir)?)
    }

    // The listener's own marks

    /// Shows at once and reaches the server when it can. Blocking.
    pub fn set_favorite(&self, item: ItemId, favorite: bool) -> Result<()> {
        let session = self.session()?;
        let library = &session.library;
        let user = library
            .track(item)?
            .map(|t| t.user)
            .or(library.album(item)?.map(|a| a.user))
            .or(library.artist(item)?.map(|a| a.user))
            .unwrap_or_default();
        // Queued first: a sync that runs in between must already see it.
        outbox::push(
            library,
            &session.outbox,
            &Pending::Favorite { item, favorite },
        )?;
        library.apply_user_data(&[(item, UserData { favorite, ..user })])?;
        let _ = session.player.send(Msg::LibraryChanged);
        self.observer.event(Event::UserData);
        Ok(())
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.close();
        if let Some(runtime) = self.runtime.take() {
            // Dropping a runtime inside another one's task panics.
            runtime.shutdown_background();
        }
    }
}

/// A server's id is its own choice, so it isn't trusted as a folder name.
fn safe(text: &str) -> String {
    let name: String = text
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(64)
        .collect();
    if name.is_empty() {
        "server".to_owned()
    } else {
        name
    }
}
