//! The records Swift sees. Ids are strings, times are milliseconds.

use lyre_core::settings as set;
use lyre_core::{CoreError, Event, SyncPhase, core as facade, player, queue};
use lyre_engine as eng;
use lyre_library as lib;
use lyre_model as model;
use lyre_output::route::{Link, RouteKind};
use lyre_server::ServerError;

use crate::{parse, rows};

#[derive(Debug, Clone, uniffi::Record)]
pub struct Config {
    pub data_dir: String,
    pub cache_dir: String,
    pub cache_bytes: u64,
    /// Stays the same for the life of the installation.
    pub device_id: String,
    pub device_name: String,
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum LyrebirdError {
    /// The sign-in ended; ask for it again.
    #[error("sign in again")]
    SignedOut,
    #[error("the user name or password is wrong")]
    BadCredentials,
    #[error("{reason}")]
    Unreachable { reason: String },
    #[error("{reason}")]
    Failed { reason: String },
}

impl LyrebirdError {
    pub(crate) fn unexpected(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "a core task ended early");
        Self::Failed {
            reason: "something went wrong inside Lyrebird".to_owned(),
        }
    }
}

impl From<CoreError> for LyrebirdError {
    fn from(error: CoreError) -> Self {
        let reason = error.to_string();
        match error {
            CoreError::SignedOut | CoreError::Server(ServerError::Unauthorized) => Self::SignedOut,
            CoreError::Server(ServerError::BadCredentials) => Self::BadCredentials,
            CoreError::Server(ServerError::Unreachable(_)) => Self::Unreachable { reason },
            _ => Self::Failed { reason },
        }
    }
}

/// Belongs in the Keychain: it holds the token.
#[derive(Clone, uniffi::Record)]
pub struct Account {
    pub server_url: String,
    pub server_id: String,
    pub user_id: String,
    pub user_name: String,
    pub token: String,
}

impl From<lyre_server::Account> for Account {
    fn from(a: lyre_server::Account) -> Self {
        Self {
            server_url: a.server_url,
            server_id: a.server_id,
            user_id: a.user_id.to_string(),
            user_name: a.user_name,
            token: a.token,
        }
    }
}

impl TryFrom<Account> for lyre_server::Account {
    type Error = LyrebirdError;

    fn try_from(a: Account) -> Result<Self, LyrebirdError> {
        Ok(Self {
            server_url: a.server_url,
            server_id: a.server_id,
            user_id: parse(&a.user_id)?,
            user_name: a.user_name,
            token: a.token,
        })
    }
}

/// Says what to read again, never what it now is.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum CoreEvent {
    NowPlaying,
    PlayState,
    Queue,
    Library {
        tracks: bool,
        albums: bool,
        artists: bool,
        playlists: bool,
    },
    UserData,
    Sync,
    Devices,
    /// Worth telling the listener once.
    Failed {
        reason: String,
    },
}

impl From<Event> for CoreEvent {
    fn from(event: Event) -> Self {
        match event {
            Event::NowPlaying => Self::NowPlaying,
            Event::PlayState => Self::PlayState,
            Event::Queue => Self::Queue,
            Event::Library(c) => Self::Library {
                tracks: c.tracks > 0,
                albums: c.albums > 0,
                artists: c.artists > 0,
                playlists: c.playlists > 0,
            },
            Event::UserData => Self::UserData,
            Event::Sync(_) => Self::Sync,
            Event::Devices => Self::Devices,
            Event::Failed(reason) => Self::Failed { reason },
        }
    }
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum SyncState {
    UpToDate,
    Importing { done: u64, total: u64 },
    Checking,
    Offline { reason: String },
    SignedOut,
}

impl From<SyncPhase> for SyncState {
    fn from(phase: SyncPhase) -> Self {
        match phase {
            SyncPhase::UpToDate => Self::UpToDate,
            SyncPhase::Importing { done, total } => Self::Importing { done, total },
            SyncPhase::Checking => Self::Checking,
            SyncPhase::Offline { reason } => Self::Offline { reason },
            SyncPhase::SignedOut => Self::SignedOut,
        }
    }
}

// Library

#[derive(Debug, Clone, uniffi::Record)]
pub struct ArtistLink {
    pub id: Option<String>,
    pub name: String,
}

impl From<model::ArtistRef> for ArtistLink {
    fn from(a: model::ArtistRef) -> Self {
        Self {
            id: a.id.map(|id| id.to_string()),
            name: a.name,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub album_id: Option<String>,
    pub album: String,
    pub artists: Vec<ArtistLink>,
    pub album_artists: Vec<ArtistLink>,
    pub disc: Option<u32>,
    pub number: Option<u32>,
    pub year: Option<i32>,
    pub duration_ms: u64,
    pub codec: String,
    pub lossless: bool,
    /// 0 when the server hasn't probed the file.
    pub sample_rate: u32,
    pub bits: Option<u8>,
    pub image_tag: Option<String>,
    pub has_lyrics: bool,
    pub favorite: bool,
    pub play_count: u32,
}

impl From<model::Track> for Track {
    fn from(t: model::Track) -> Self {
        let format = t.format.as_ref();
        Self {
            id: t.id.to_string(),
            title: t.title,
            album_id: t.album_id.map(|id| id.to_string()),
            album: t.album,
            artists: rows(t.artists),
            album_artists: rows(t.album_artists),
            disc: t.disc,
            number: t.number,
            year: t.year,
            duration_ms: t.duration_ms,
            codec: format.map_or_else(String::new, |f| codec(f).to_owned()),
            lossless: format.is_some_and(|f| f.codec.is_lossless()),
            sample_rate: format.map_or(0, |f| f.sample_rate),
            bits: format.and_then(|f| f.bits),
            image_tag: t.image_tag,
            has_lyrics: t.has_lyrics,
            favorite: t.user.favorite,
            play_count: t.user.play_count,
        }
    }
}

fn codec(format: &model::AudioFormat) -> &str {
    match format.codec {
        model::Codec::Flac => "FLAC",
        model::Codec::Alac => "ALAC",
        model::Codec::Pcm => "PCM",
        model::Codec::Mp3 => "MP3",
        model::Codec::Aac => "AAC",
        model::Codec::Opus => "Opus",
        model::Codec::Vorbis => "Vorbis",
        model::Codec::Other => &format.container,
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Album {
    pub id: String,
    pub title: String,
    pub artists: Vec<ArtistLink>,
    pub year: Option<i32>,
    pub genres: Vec<String>,
    pub image_tag: Option<String>,
    pub blurhash: Option<String>,
    pub favorite: bool,
    /// Of all its tracks together.
    pub play_count: u32,
}

impl From<model::Album> for Album {
    fn from(a: model::Album) -> Self {
        Self {
            id: a.id.to_string(),
            title: a.title,
            artists: rows(a.artists),
            year: a.year,
            genres: a.genres,
            image_tag: a.image_tag,
            blurhash: a.blurhash,
            favorite: a.user.favorite,
            play_count: a.user.play_count,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub image_tag: Option<String>,
    pub blurhash: Option<String>,
    pub favorite: bool,
}

impl From<model::Artist> for Artist {
    fn from(a: model::Artist) -> Self {
        Self {
            id: a.id.to_string(),
            name: a.name,
            image_tag: a.image_tag,
            blurhash: a.blurhash,
            favorite: a.user.favorite,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub image_tag: Option<String>,
}

impl From<model::Playlist> for Playlist {
    fn from(p: model::Playlist) -> Self {
        Self {
            id: p.id.to_string(),
            name: p.name,
            image_tag: p.image_tag,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlaylistRow {
    /// The same track can appear twice, so rows go by this.
    pub entry_id: String,
    pub track: Track,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct AlbumPage {
    pub album: Album,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct ArtistPage {
    pub artist: Artist,
    pub albums: Vec<Album>,
    pub most_played: Vec<Track>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct SearchResults {
    pub tracks: Vec<Track>,
    pub albums: Vec<Album>,
    pub artists: Vec<Artist>,
    pub playlists: Vec<Playlist>,
}

impl From<lib::SearchResults> for SearchResults {
    fn from(r: lib::SearchResults) -> Self {
        Self {
            tracks: rows(r.tracks),
            albums: rows(r.albums),
            artists: rows(r.artists),
            playlists: rows(r.playlists),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct LetterStart {
    pub letter: String,
    pub offset: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Genre {
    pub name: String,
    pub tracks: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct LyricLine {
    /// None when the lyrics aren't timed.
    pub start_ms: Option<u64>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum ItemKind {
    Track,
    Album,
    Artist,
    Playlist,
}

impl From<ItemKind> for lib::Kind {
    fn from(kind: ItemKind) -> Self {
        match kind {
            ItemKind::Track => Self::Track,
            ItemKind::Album => Self::Album,
            ItemKind::Artist => Self::Artist,
            ItemKind::Playlist => Self::Playlist,
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum LibrarySort {
    Name,
    Artist,
    Year,
    Added,
    PlayCount,
    LastPlayed,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct LibraryFilter {
    #[uniffi(default = false)]
    pub favorites: bool,
    #[uniffi(default = None)]
    pub artist_id: Option<String>,
    #[uniffi(default = None)]
    pub genre: Option<String>,
    #[uniffi(default = None)]
    pub from_year: Option<i32>,
    #[uniffi(default = None)]
    pub to_year: Option<i32>,
    #[uniffi(default = false)]
    pub lossless: bool,
    #[uniffi(default = false)]
    pub hi_res: bool,
}

impl TryFrom<LibraryFilter> for lib::Filter {
    type Error = LyrebirdError;

    fn try_from(f: LibraryFilter) -> Result<Self, LyrebirdError> {
        let years = (f.from_year.is_some() || f.to_year.is_some()).then(|| {
            (
                f.from_year.unwrap_or(i32::MIN),
                f.to_year.unwrap_or(i32::MAX),
            )
        });
        Ok(Self {
            favorites: f.favorites,
            artist: f.artist_id.as_deref().map(parse).transpose()?,
            genre: f.genre,
            years,
            lossless: f.lossless,
            hi_res: f.hi_res,
        })
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct LibraryQuery {
    pub sort: LibrarySort,
    pub descending: bool,
    pub filter: LibraryFilter,
}

impl TryFrom<LibraryQuery> for lib::Query {
    type Error = LyrebirdError;

    fn try_from(q: LibraryQuery) -> Result<Self, LyrebirdError> {
        let sort = match q.sort {
            LibrarySort::Name => lib::Sort::Name,
            LibrarySort::Artist => lib::Sort::Artist,
            LibrarySort::Year => lib::Sort::Year,
            LibrarySort::Added => lib::Sort::Added,
            LibrarySort::PlayCount => lib::Sort::PlayCount,
            LibrarySort::LastPlayed => lib::Sort::LastPlayed,
        };
        Ok(Self {
            sort,
            descending: q.descending,
            filter: q.filter.try_into()?,
        })
    }
}

// Playing

/// Something that can be played as a whole, however large it is.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum Source {
    Tracks {
        ids: Vec<String>,
    },
    Library {
        query: LibraryQuery,
    },
    Album {
        id: String,
    },
    Artist {
        id: String,
    },
    Playlist {
        id: String,
    },
    /// Tracks the server picks to go with this one. Different every time.
    Mix {
        id: String,
    },
}

impl TryFrom<Source> for facade::Source {
    type Error = LyrebirdError;

    fn try_from(source: Source) -> Result<Self, LyrebirdError> {
        Ok(match source {
            Source::Tracks { ids } => {
                Self::Tracks(ids.iter().map(|id| parse(id)).collect::<Result<_, _>>()?)
            }
            Source::Library { query } => Self::Library(query.try_into()?),
            Source::Album { id } => Self::Album(parse(&id)?),
            Source::Artist { id } => Self::Artist(parse(&id)?),
            Source::Playlist { id } => Self::Playlist(parse(&id)?),
            Source::Mix { id } => Self::Mix(parse(&id)?),
        })
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum PlayStatus {
    Stopped,
    Buffering,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl From<RepeatMode> for queue::Repeat {
    fn from(mode: RepeatMode) -> Self {
        match mode {
            RepeatMode::Off => Self::Off,
            RepeatMode::All => Self::All,
            RepeatMode::One => Self::One,
        }
    }
}

impl From<queue::Repeat> for RepeatMode {
    fn from(repeat: queue::Repeat) -> Self {
        match repeat {
            queue::Repeat::Off => Self::Off,
            queue::Repeat::All => Self::All,
            queue::Repeat::One => Self::One,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct PlaybackState {
    /// The queue row playing now.
    pub entry: Option<u64>,
    pub track: Option<Track>,
    pub status: PlayStatus,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub shuffle: bool,
    pub repeat: RepeatMode,
    /// Times the sound broke up since the app opened.
    pub underruns: u64,
}

impl From<facade::Playback> for PlaybackState {
    fn from(p: facade::Playback) -> Self {
        let (entry, track) = p
            .now
            .map_or((None, None), |n| (Some(n.row.0), Some(n.track.into())));
        Self {
            entry,
            track,
            status: match p.state {
                eng::PlayState::Stopped => PlayStatus::Stopped,
                eng::PlayState::Buffering => PlayStatus::Buffering,
                eng::PlayState::Playing => PlayStatus::Playing,
                eng::PlayState::Paused => PlayStatus::Paused,
            },
            position_ms: millis(p.position),
            duration_ms: millis(p.duration),
            shuffle: p.shuffle,
            repeat: p.repeat.into(),
            underruns: p.underruns,
        }
    }
}

fn millis(d: std::time::Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct QueueRow {
    pub entry: u64,
    /// None when the track has left the library.
    pub track: Option<Track>,
    /// Added by the listener, not by what they pressed play on.
    pub by_hand: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct QueuePage {
    pub rows: Vec<QueueRow>,
    /// Position in the whole queue, not in this page.
    pub current: Option<u32>,
    pub total: u32,
}

impl From<facade::QueuePage> for QueuePage {
    fn from(page: facade::QueuePage) -> Self {
        let small = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            rows: page
                .rows
                .into_iter()
                .map(|(row, track)| QueueRow {
                    entry: row.entry.0,
                    track: track.map(Into::into),
                    by_hand: row.by_hand,
                })
                .collect(),
            current: page.current.map(small),
            total: small(page.total),
        }
    }
}

// Sound

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum LoudnessMode {
    Off,
    Track,
    Album,
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum FilterShape {
    Peak,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct EqBand {
    pub shape: FilterShape,
    pub hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct SoundSettings {
    /// None: the HDB 630 when connected, otherwise the system's choice.
    pub device_id: Option<String>,
    /// None follows each track.
    pub fixed_rate: Option<u32>,
    pub exclusive: bool,
    pub loudness: LoudnessMode,
    pub eq_enabled: bool,
    pub eq: Vec<EqBand>,
    pub crossfade_ms: u32,
    pub volume: f32,
}

impl From<set::Settings> for SoundSettings {
    fn from(s: set::Settings) -> Self {
        Self {
            device_id: s.device,
            fixed_rate: s.fixed_rate,
            exclusive: s.exclusive,
            loudness: match s.loudness {
                set::LoudnessMode::Off => LoudnessMode::Off,
                set::LoudnessMode::Track => LoudnessMode::Track,
                set::LoudnessMode::Album => LoudnessMode::Album,
            },
            eq_enabled: s.eq_enabled,
            eq: s
                .eq
                .into_iter()
                .map(|b| EqBand {
                    shape: match b.kind {
                        set::FilterKind::Peak => FilterShape::Peak,
                        set::FilterKind::LowShelf => FilterShape::LowShelf,
                        set::FilterKind::HighShelf => FilterShape::HighShelf,
                    },
                    hz: b.hz,
                    gain_db: b.gain_db,
                    q: b.q,
                })
                .collect(),
            crossfade_ms: s.crossfade_ms,
            volume: s.volume,
        }
    }
}

impl From<SoundSettings> for set::Settings {
    fn from(s: SoundSettings) -> Self {
        Self {
            device: s.device_id,
            fixed_rate: s.fixed_rate,
            exclusive: s.exclusive,
            loudness: match s.loudness {
                LoudnessMode::Off => set::LoudnessMode::Off,
                LoudnessMode::Track => set::LoudnessMode::Track,
                LoudnessMode::Album => set::LoudnessMode::Album,
            },
            eq_enabled: s.eq_enabled,
            eq: s
                .eq
                .into_iter()
                .map(|b| set::EqBand {
                    kind: match b.shape {
                        FilterShape::Peak => set::FilterKind::Peak,
                        FilterShape::LowShelf => set::FilterKind::LowShelf,
                        FilterShape::HighShelf => set::FilterKind::HighShelf,
                    },
                    hz: b.hz,
                    gain_db: b.gain_db,
                    q: b.q,
                })
                .collect(),
            crossfade_ms: s.crossfade_ms,
            volume: s.volume,
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum RouteName {
    HdbUsb,
    HdbDongle,
    HdbBluetooth,
    HeadphoneJack,
    Speakers,
    Other,
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum LinkQuality {
    Lossless,
    Lossy,
    Unknown,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct DeviceFormat {
    pub sample_rate: u32,
    pub bits: u8,
}

impl From<lyre_signal::DeviceFormat> for DeviceFormat {
    fn from(f: lyre_signal::DeviceFormat) -> Self {
        Self {
            sample_rate: f.sample_rate,
            bits: f.bits,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct OutputDevice {
    pub id: String,
    pub name: String,
    pub route: RouteName,
    pub link: LinkQuality,
    /// Delay after the one macOS knows about, for timed lyrics.
    pub extra_latency_ms: u32,
    pub formats: Vec<DeviceFormat>,
}

impl From<eng::DeviceInfo> for OutputDevice {
    fn from(d: eng::DeviceInfo) -> Self {
        let route = lyre_output::route::classify(&d);
        Self {
            id: d.id.0,
            name: d.name,
            route: match route.kind {
                RouteKind::HdbUsb => RouteName::HdbUsb,
                RouteKind::HdbDongle => RouteName::HdbDongle,
                RouteKind::HdbBluetooth => RouteName::HdbBluetooth,
                RouteKind::HeadphoneJack => RouteName::HeadphoneJack,
                RouteKind::Speakers => RouteName::Speakers,
                RouteKind::Other => RouteName::Other,
            },
            link: match route.link {
                Link::Lossless => LinkQuality::Lossless,
                Link::Lossy => LinkQuality::Lossy,
                Link::Unknown => LinkQuality::Unknown,
            },
            extra_latency_ms: route.extra_latency_ms,
            formats: rows(d.formats),
        }
    }
}

#[derive(Debug, Clone, Copy, uniffi::Enum)]
pub enum Verdict {
    BitExact,
    BitExactToDevice,
    Processed,
    Converted,
    LossySource,
    LossyLink,
}

/// From the file to the ear.
#[derive(Debug, Clone, uniffi::Record)]
pub struct SignalPath {
    pub source_rate: u32,
    /// None for a lossy file.
    pub source_bits: Option<u8>,
    pub output: DeviceFormat,
    pub resampled: bool,
    pub dithered_to: Option<u8>,
    pub device: Option<OutputDevice>,
    pub verdict: Verdict,
}

impl From<player::SignalPath> for SignalPath {
    fn from(p: player::SignalPath) -> Self {
        Self {
            source_rate: p.source.sample_rate,
            source_bits: p.source.bits,
            output: p.plan.device.into(),
            resampled: p.plan.resample.is_some(),
            dithered_to: p.plan.dither_bits,
            device: p.device.map(Into::into),
            verdict: match p.verdict {
                player::Verdict::BitExact => Verdict::BitExact,
                player::Verdict::BitExactToDevice => Verdict::BitExactToDevice,
                player::Verdict::Processed => Verdict::Processed,
                player::Verdict::Converted => Verdict::Converted,
                player::Verdict::LossySource => Verdict::LossySource,
                player::Verdict::LossyLink => Verdict::LossyLink,
            },
        }
    }
}

/// The dongle's own report of what it sends over the air. A field is None
/// until the dongle has said.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct DongleStatus {
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub bits: Option<u8>,
    /// The headphones' microphone is in use, so playback is at call quality.
    pub in_call: bool,
}
