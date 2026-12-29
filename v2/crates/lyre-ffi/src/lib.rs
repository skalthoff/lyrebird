//! The interface the Swift app calls.
//!
//! Thin on purpose: it renames and converts, and decides nothing. Calls that
//! read the disk or the network are async and run on the core's own threads.
//! The plain ones only read memory or send a message, so they are safe on the
//! main thread. The audio thread never comes here.

mod dongle;
mod types;

use std::sync::Arc;
use std::time::Duration;

use lyre_core::core::Playback;
use lyre_core::player::Command;
use lyre_core::{Core, CoreConfig};
use lyre_engine::{EntryId, OutputBackend};
use lyre_library::{Filter, Library};
use lyre_model::ItemId;

pub use types::*;

uniffi::setup_scaffolding!();

#[uniffi::export(with_foreign)]
pub trait Listener: Send + Sync {
    /// Called on a background thread. Hop to the main actor and return.
    fn on_event(&self, event: CoreEvent);
}

struct Forward(Arc<dyn Listener>);

impl lyre_core::Observer for Forward {
    fn event(&self, event: lyre_core::Event) {
        self.0.on_event(event.into());
    }
}

#[derive(uniffi::Object)]
pub struct MusicCore {
    core: Arc<Core>,
    dongle: dongle::Dongle,
}

type Result<T> = std::result::Result<T, LyrebirdError>;

impl MusicCore {
    /// Runs a blocking read where it can't stall anything.
    async fn read<T: Send + 'static>(
        &self,
        call: impl FnOnce(&Library) -> lyre_library::Result<T> + Send + 'static,
    ) -> Result<T> {
        let library = self.core.library()?;
        self.blocking(move |_| Ok(call(&library)?)).await
    }

    async fn blocking<T: Send + 'static>(
        &self,
        call: impl FnOnce(&Arc<Core>) -> std::result::Result<T, lyre_core::CoreError> + Send + 'static,
    ) -> Result<T> {
        let core = self.core.clone();
        let done = self.core.handle().spawn_blocking(move || call(&core)).await;
        done.map_err(LyrebirdError::unexpected)?.map_err(Into::into)
    }

    /// Runs a network call on the core's own runtime, whatever thread Swift
    /// is waiting on.
    async fn network<T, Fut>(&self, call: impl FnOnce(Arc<Core>) -> Fut) -> Result<T>
    where
        T: Send + 'static,
        Fut: Future<Output = std::result::Result<T, lyre_core::CoreError>> + Send + 'static,
    {
        let done = self.core.handle().spawn(call(self.core.clone())).await;
        done.map_err(LyrebirdError::unexpected)?.map_err(Into::into)
    }

    fn send(&self, command: Command) {
        // Signed out: there is nothing to control, and no screen that could
        // have asked.
        let _ = self.core.command(command);
    }
}

#[uniffi::export]
impl MusicCore {
    #[uniffi::constructor]
    pub fn new(config: Config, listener: Arc<dyn Listener>) -> Result<Arc<Self>> {
        start_log();
        let config = CoreConfig {
            data_dir: config.data_dir.into(),
            cache_dir: config.cache_dir.into(),
            cache_bytes: config.cache_bytes,
            credentials: lyre_server::Credentials {
                device_id: config.device_id,
                device_name: config.device_name,
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
            backend: backend(),
        };
        let core = Core::new(config, Arc::new(Forward(listener.clone())))?;
        Ok(Arc::new(Self {
            core: Arc::new(core),
            dongle: dongle::Dongle::watch(listener),
        }))
    }

    // Signing in

    pub async fn sign_in(
        &self,
        address: String,
        user: String,
        password: String,
    ) -> Result<Account> {
        self.network(move |core| async move {
            Ok(core.sign_in(&address, &user, &password).await?.into())
        })
        .await
    }

    pub async fn open(&self, account: Account) -> Result<()> {
        let account = account.try_into()?;
        self.blocking(move |core| core.open(account)).await
    }

    pub async fn sign_out(&self) -> Result<()> {
        self.network(move |core| async move { core.sign_out().await })
            .await
    }

    /// Blocks for a moment. Call when the app quits.
    pub fn close(&self) {
        self.core.close();
    }

    pub fn sync_state(&self) -> SyncState {
        self.core.sync_phase().into()
    }

    pub fn refresh(&self) {
        let _ = self.core.refresh();
    }

    // Playing

    /// Queues everything in `source` and begins at position `start`. Name the
    /// `track` that was drawn there, in case the list has changed since.
    pub async fn play(
        &self,
        source: Source,
        start: u32,
        track: Option<String>,
        shuffle: Option<bool>,
    ) -> Result<()> {
        let source = source.try_into()?;
        let track = track.as_deref().map(parse).transpose()?;
        self.network(
            move |core| async move { core.play(source, start as usize, track, shuffle).await },
        )
        .await
    }

    /// Adds `source` straight after the current track, or at the end.
    pub async fn enqueue(&self, source: Source, next: bool) -> Result<u32> {
        let source = source.try_into()?;
        self.network(move |core| async move {
            let tracks = core.resolve(source).await?;
            let count = u32::try_from(tracks.len()).unwrap_or(u32::MAX);
            core.command(if next {
                Command::PlayNext(tracks)
            } else {
                Command::Append(tracks)
            })?;
            Ok(count)
        })
        .await
    }

    pub fn playback(&self) -> Option<PlaybackState> {
        self.core.playback().map(|p: Playback| p.into())
    }

    pub async fn queue(&self, offset: u32, limit: u32) -> Result<QueuePage> {
        self.blocking(move |core| Ok(core.queue(offset as usize, limit as usize)?.into()))
            .await
    }

    pub fn toggle(&self) {
        self.send(Command::Toggle);
    }

    pub fn resume(&self) {
        self.send(Command::Resume);
    }

    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    pub fn skip_next(&self) {
        self.send(Command::Next);
    }

    pub fn skip_previous(&self) {
        self.send(Command::Previous);
    }

    pub fn seek(&self, position_ms: u64) {
        self.send(Command::Seek(Duration::from_millis(position_ms)));
    }

    pub fn jump(&self, entry: u64) {
        self.send(Command::Jump(EntryId(entry)));
    }

    pub fn remove_from_queue(&self, entries: Vec<u64>) {
        self.send(Command::Remove(entries.into_iter().map(EntryId).collect()));
    }

    pub fn move_in_queue(&self, entry: u64, before: Option<u64>) {
        self.send(Command::Move {
            entry: EntryId(entry),
            before: before.map(EntryId),
        });
    }

    pub fn clear_upcoming(&self) {
        self.send(Command::ClearUpcoming);
    }

    pub fn set_shuffle(&self, on: bool) {
        self.send(Command::Shuffle(on));
    }

    pub fn set_repeat(&self, repeat: RepeatMode) {
        self.send(Command::Repeat(repeat.into()));
    }

    // Sound

    pub fn settings(&self) -> SoundSettings {
        self.core.settings().into()
    }

    pub async fn set_settings(&self, settings: SoundSettings) -> Result<()> {
        self.blocking(move |core| core.set_settings(settings.into()))
            .await
    }

    pub async fn devices(&self) -> Result<Vec<OutputDevice>> {
        self.blocking(|core| Ok(core.devices().into_iter().map(Into::into).collect()))
            .await
    }

    pub async fn active_device(&self) -> Result<Option<OutputDevice>> {
        self.blocking(|core| Ok(core.active_device().map(Into::into)))
            .await
    }

    pub async fn signal_path(&self) -> Result<Option<SignalPath>> {
        self.blocking(|core| Ok(core.signal_path().map(Into::into)))
            .await
    }

    /// What the BTD 700 says about its radio link. None without the dongle.
    pub fn dongle_status(&self) -> Option<DongleStatus> {
        self.dongle.status()
    }

    // Library

    pub async fn tracks(&self, query: LibraryQuery, offset: u64, limit: u32) -> Result<Vec<Track>> {
        let query = query.try_into()?;
        self.read(move |l| Ok(rows(l.tracks(&query, offset, limit)?)))
            .await
    }

    pub async fn albums(&self, query: LibraryQuery, offset: u64, limit: u32) -> Result<Vec<Album>> {
        let query = query.try_into()?;
        self.read(move |l| Ok(rows(l.albums(&query, offset, limit)?)))
            .await
    }

    pub async fn artists(
        &self,
        query: LibraryQuery,
        offset: u64,
        limit: u32,
    ) -> Result<Vec<Artist>> {
        let query = query.try_into()?;
        self.read(move |l| Ok(rows(l.artists(&query, offset, limit)?)))
            .await
    }

    pub async fn playlists(&self) -> Result<Vec<Playlist>> {
        self.read(|l| Ok(rows(l.playlists()?))).await
    }

    pub async fn count(&self, kind: ItemKind, filter: LibraryFilter) -> Result<u64> {
        let filter: Filter = filter.try_into()?;
        self.read(move |l| l.count(kind.into(), &filter)).await
    }

    /// Where each letter starts in a list sorted by name.
    pub async fn sections(
        &self,
        kind: ItemKind,
        filter: LibraryFilter,
    ) -> Result<Vec<LetterStart>> {
        let filter: Filter = filter.try_into()?;
        self.read(move |l| {
            let sections = l.sections(kind.into(), &filter)?;
            Ok(sections
                .into_iter()
                .map(|s| LetterStart {
                    letter: s.letter.to_string(),
                    offset: s.offset,
                })
                .collect())
        })
        .await
    }

    pub async fn genres(&self) -> Result<Vec<Genre>> {
        self.read(|l| {
            Ok(l.genres()?
                .into_iter()
                .map(|(name, tracks)| Genre { name, tracks })
                .collect())
        })
        .await
    }

    pub async fn album(&self, id: String) -> Result<Option<AlbumPage>> {
        let id: ItemId = parse(&id)?;
        self.read(move |l| {
            let Some(album) = l.album(id)? else {
                return Ok(None);
            };
            Ok(Some(AlbumPage {
                album: album.into(),
                tracks: rows(l.album_tracks(id)?),
            }))
        })
        .await
    }

    pub async fn artist(&self, id: String) -> Result<Option<ArtistPage>> {
        let id: ItemId = parse(&id)?;
        self.read(move |l| {
            let Some(artist) = l.artist(id)? else {
                return Ok(None);
            };
            let filter = Filter {
                artist: Some(id),
                ..Filter::default()
            };
            let most_played = lyre_library::Query {
                sort: lyre_library::Sort::PlayCount,
                descending: true,
                filter,
            };
            Ok(Some(ArtistPage {
                artist: artist.into(),
                albums: rows(l.artist_albums(id)?),
                most_played: rows(l.tracks(&most_played, 0, 10)?),
            }))
        })
        .await
    }

    pub async fn playlist_tracks(&self, id: String) -> Result<Vec<PlaylistRow>> {
        let id: ItemId = parse(&id)?;
        self.read(move |l| {
            let entries = l.playlist_entries(id)?.into_iter();
            Ok(entries
                .map(|(e, t)| PlaylistRow {
                    entry_id: e.entry_id,
                    track: t.into(),
                })
                .collect())
        })
        .await
    }

    pub async fn search(&self, text: String, limit: u32) -> Result<SearchResults> {
        self.read(move |l| Ok(l.search(&text, limit)?.into())).await
    }

    pub async fn set_favorite(&self, id: String, favorite: bool) -> Result<()> {
        let id = parse(&id)?;
        self.blocking(move |core| core.set_favorite(id, favorite))
            .await
    }

    // From the server, on demand

    /// None when the track has none.
    pub async fn lyrics(&self, track: String) -> Result<Option<Vec<LyricLine>>> {
        let id = parse(&track)?;
        self.network(move |core| async move {
            let lines = core.client()?.lyrics(id).await?;
            Ok(lines.map(|lines| {
                lines
                    .into_iter()
                    .map(|l| LyricLine {
                        start_ms: l.start_ms,
                        text: l.text,
                    })
                    .collect()
            }))
        })
        .await
    }

    pub async fn similar_albums(&self, album: String, limit: u32) -> Result<Vec<Album>> {
        let id = parse(&album)?;
        self.network(move |core| async move {
            Ok(rows(core.client()?.similar_albums(id, limit).await?))
        })
        .await
    }

    /// Needs no sign-in, so any image loader can use it.
    pub fn image_url(&self, id: String, tag: String, pixels: u32) -> Option<String> {
        Some(
            self.core
                .client()
                .ok()?
                .image_url(id.parse().ok()?, &tag, pixels),
        )
    }

    pub fn cached_audio_bytes(&self) -> u64 {
        self.core.cache().map_or(0, |c| c.used_bytes())
    }

    pub async fn clear_cached_audio(&self) -> Result<()> {
        self.blocking(|core| Ok(core.cache()?.clear()?)).await
    }
}

/// The equalizer's effect in dB at each frequency, for drawing it.
#[uniffi::export]
pub fn eq_response(bands: Vec<EqBand>, frequencies: Vec<f64>) -> Vec<f64> {
    let settings = SoundSettings {
        eq_enabled: true,
        eq: bands,
        ..lyre_core::Settings::default().into()
    };
    let curve = lyre_core::Settings::from(settings).engine_config().eq;
    let bands = lyre_signal::eq::EqCurve {
        preamp_db: 0.0,
        ..curve
    };
    frequencies
        .into_iter()
        .map(|hz| bands.response_db(hz, 96_000))
        .collect()
}

fn rows<A: Into<B>, B>(items: Vec<A>) -> Vec<B> {
    items.into_iter().map(Into::into).collect()
}

fn parse(id: &str) -> Result<ItemId> {
    id.parse().map_err(|_| LyrebirdError::Failed {
        reason: "that isn't an item".to_owned(),
    })
}

#[cfg(target_os = "macos")]
fn backend() -> Arc<dyn OutputBackend> {
    lyre_output::coreaudio::CoreAudio::new()
}

/// Elsewhere there is only a simulated device, for testing the bindings.
#[cfg(not(target_os = "macos"))]
fn backend() -> Arc<dyn OutputBackend> {
    use lyre_engine::{DeviceId, DeviceInfo, Transport, sim};
    sim::SimBackend::new(vec![DeviceInfo {
        id: DeviceId("simulated".to_owned()),
        name: "HDB 630".to_owned(),
        transport: Transport::Usb,
        formats: sim::HDB_630_USB.to_vec(),
    }])
}

/// Console.app shows these under the app's own name.
fn start_log() {
    #[cfg(target_os = "macos")]
    {
        use tracing_subscriber::layer::SubscriberExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;
        let _ = tracing_subscriber::registry()
            .with(tracing_subscriber::filter::LevelFilter::INFO)
            .with(tracing_oslog::OsLogger::new("org.lyrebird.desktop", "core"))
            .try_init();
    }
}
