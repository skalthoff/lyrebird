//! A whole app without a window: a fake Jellyfin server, the real core, and a
//! simulated pair of headphones that records every sample.

#![allow(dead_code, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lyre_core::core::{Core, CoreConfig, Event, Observer, Playback};
use lyre_engine::{DeviceId, DeviceInfo, Transport, sim};
use lyre_model::ItemId;
use lyre_server::{Account, Credentials};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};

pub const RATE: u32 = 44_100;

pub fn id(kind: u8, n: u8) -> ItemId {
    let mut bytes = [0; 16];
    bytes[0] = kind;
    bytes[15] = n;
    ItemId(bytes)
}

pub fn track_id(n: u8) -> ItemId {
    id(1, n)
}

pub fn playlist_id(n: u8) -> ItemId {
    id(4, n)
}

pub fn album_id(n: u8) -> ItemId {
    id(2, n)
}

/// Interleaved 16-bit stereo that differs in every track and every frame, so
/// a frame that is lost, doubled or out of place always shows.
pub fn samples(track: u8, frames: usize) -> Vec<i16> {
    let mut state = 0x9E37_79B9_u32.wrapping_mul(u32::from(track) + 1);
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state >> 18) as i16 - 8192
    };
    (0..frames * 2).map(|_| next()).collect()
}

pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = u32::try_from(samples.len() * 2).unwrap();
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    for half in [1u16, 2] {
        out.extend(half.to_le_bytes());
    }
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 4).to_le_bytes());
    for half in [4u16, 16] {
        out.extend(half.to_le_bytes());
    }
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// Samples in the ramp with which sound begins in the middle of a track.
pub const RAMP: usize = 2 * 221;

/// Says where two recordings differ, instead of printing them.
#[track_caller]
pub fn assert_same(heard: &[i16], expected: &[i16]) {
    let first = heard.iter().zip(expected).position(|(a, b)| a != b);
    assert!(
        first.is_none() && heard.len() == expected.len(),
        "heard {} samples instead of {}, and the first difference is at {first:?}",
        heard.len(),
        expected.len()
    );
}

pub struct FakeTrack {
    pub number: u8,
    pub album: u8,
    pub file: Vec<u8>,
    pub frames: usize,
    pub gain_db: Option<f32>,
}

pub struct FakePlaylist {
    pub number: u8,
    pub name: String,
    /// The day of 2024 on which its songs last changed.
    pub changed: u8,
    pub tracks: Vec<u8>,
}

/// What the server has, and what it was told.
#[derive(Default)]
pub struct Shelf {
    pub tracks: Vec<FakeTrack>,
    pub favorites: HashMap<String, bool>,
    pub playlists: Vec<FakePlaylist>,
    /// Tracks without a file, for a library of any size.
    pub more: Vec<u16>,
    /// Ids changed since any moment, for the delta requests.
    pub changed: Vec<ItemId>,
    pub posts: Vec<(String, Value)>,
    pub requests: Vec<String>,
}

type Hook = Box<dyn Fn(&str) + Send>;

pub struct Server {
    pub shelf: Mutex<Shelf>,
    pub online: AtomicBool,
    /// Runs before each answer is made up, to act at an exact moment.
    pub hook: Mutex<Option<Hook>>,
    /// Holds back answers to requests that contain the text. They still say
    /// what was true when they were asked for.
    pub slow: Mutex<Option<(String, Duration)>>,
    /// Something that isn't the server says no to everything.
    pub impostor: AtomicBool,
}

struct Answer(Arc<Server>);

impl Respond for Answer {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let answer = self.answer(request);
        match &*self.0.slow.lock() {
            Some((text, delay)) if request.url.as_str().contains(text) => answer.set_delay(*delay),
            _ => answer,
        }
    }
}

impl Answer {
    fn answer(&self, request: &Request) -> ResponseTemplate {
        let server = &self.0;
        let path = request.url.path().to_owned();
        if let Some(hook) = &*server.hook.lock() {
            hook(&format!("{path}?{}", request.url.query().unwrap_or("")));
        }
        if server.impostor.load(Ordering::SeqCst) {
            return ResponseTemplate::new(404).set_body_raw("<p>Not here</p>", "text/html");
        }
        if !server.online.load(Ordering::SeqCst) {
            return ResponseTemplate::new(503);
        }
        let query: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
        let mut shelf = server.shelf.lock();
        shelf.requests.push(format!("{} {path}", request.method));
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        match (
            request.method.as_str(),
            path.trim_matches('/')
                .split('/')
                .collect::<Vec<_>>()
                .as_slice(),
        ) {
            ("GET", ["System", ..]) => {
                json_page(json!({ "Id": "server", "ServerName": "Test", "Version": "12.0.0" }))
            }
            ("GET", ["Items"]) => json_page(items(&shelf, &query)),
            ("GET", ["Playlists", id, "Items"]) => {
                let found = shelf
                    .playlists
                    .iter()
                    .find(|p| playlist_id(p.number).to_string() == *id);
                found.map_or(ResponseTemplate::new(404), |p| {
                    let songs = p.tracks.iter().enumerate().map(|(i, n)| {
                        json!({ "Id": track_id(*n), "Type": "Audio", "PlaylistItemId": format!("{i}-{n}") })
                    });
                    json_page(json!({ "Items": songs.collect::<Vec<_>>(), "TotalRecordCount": p.tracks.len() }))
                })
            }
            ("GET", ["Items", _, "InstantMix"]) => {
                let query = HashMap::from([("IncludeItemTypes".into(), "Audio".into())]);
                json_page(items(&shelf, &query))
            }
            ("GET", ["Audio", id, "stream"]) => {
                let found = shelf
                    .tracks
                    .iter()
                    .find(|t| track_id(t.number).to_string() == *id);
                found.map_or(ResponseTemplate::new(404), |t| ranged(&t.file, request))
            }
            ("POST" | "DELETE", ["UserFavoriteItems", id]) => {
                let on = request.method.as_str() == "POST";
                shelf.favorites.insert((*id).to_owned(), on);
                json_page(json!({ "IsFavorite": on, "PlayCount": 0 }))
            }
            ("POST", ["Sessions", ..]) => {
                shelf.posts.push((path, body));
                ResponseTemplate::new(204)
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

fn json_page(body: Value) -> ResponseTemplate {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    ResponseTemplate::new(200)
        .insert_header("Date", http_date(now).as_str())
        .set_body_json(body)
}

/// Enough of RFC 1123 for a header; the days since 1970 become a date.
fn http_date(unix: u64) -> String {
    let (days, secs) = (unix / 86_400, unix % 86_400);
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + u64::from(month <= 2);
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let weekdays = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} GMT",
        weekdays[(days % 7) as usize],
        months[(month - 1) as usize],
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

fn ranged(file: &[u8], request: &Request) -> ResponseTemplate {
    let range = request
        .headers
        .get("range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (start, end) = v.strip_prefix("bytes=")?.split_once('-')?;
            let end = end
                .parse()
                .map_or(file.len() - 1, |e: usize| e.min(file.len() - 1));
            Some((start.parse::<usize>().ok()?, end))
        });
    let template = |status| {
        ResponseTemplate::new(status)
            .insert_header("Accept-Ranges", "bytes")
            .insert_header("Last-Modified", "Mon, 01 Jan 2024 00:00:00 GMT")
    };
    match range {
        Some((start, end)) if start <= end => template(206)
            .insert_header(
                "Content-Range",
                format!("bytes {start}-{end}/{}", file.len()).as_str(),
            )
            .set_body_raw(file[start..=end].to_vec(), "audio/wav"),
        Some(_) => ResponseTemplate::new(416),
        None => template(200).set_body_raw(file.to_vec(), "audio/wav"),
    }
}

fn items(shelf: &Shelf, query: &HashMap<String, String>) -> Value {
    let kinds = query.get("IncludeItemTypes").map_or("", String::as_str);
    let delta =
        query.contains_key("MinDateLastSaved") || query.contains_key("MinDateLastSavedForUser");
    let user = |id: &ItemId| json!({ "IsFavorite": shelf.favorites.get(&id.to_string()).copied().unwrap_or(false), "PlayCount": 0 });
    let mut all = Vec::new();
    for kind in kinds.split(',') {
        match kind {
            "Audio" => all.extend(shelf.tracks.iter().map(|t| {
                let id = track_id(t.number);
                (id, json!({
                    "Id": id, "Type": "Audio", "Name": format!("Track {}", t.number),
                    "Album": format!("Album {}", t.album), "AlbumId": album_id(t.album),
                    "AlbumArtists": [{ "Id": self::id(3, 1), "Name": "Artist" }],
                    "ArtistItems": [{ "Id": self::id(3, 1), "Name": "Artist" }],
                    "IndexNumber": t.number, "ParentIndexNumber": 1,
                    "RunTimeTicks": t.frames as i64 * 10_000_000 / i64::from(RATE),
                    "NormalizationGain": t.gain_db,
                    "DateCreated": "2024-01-01T00:00:00Z", "UserData": user(&id),
                    "MediaSources": [{ "Container": "wav", "Size": t.file.len(), "Bitrate": 1_411_200,
                        "MediaStreams": [{ "Type": "Audio", "Codec": "pcm_s16le", "SampleRate": RATE,
                            "BitDepth": 16, "Channels": 2 }] }],
                }))
            })),
            "Playlist" => all.extend(shelf.playlists.iter().map(|p| {
                let id = playlist_id(p.number);
                (id, json!({ "Id": id, "Type": "Playlist", "Name": p.name,
                    "DateLastMediaAdded": format!("2024-01-{:02}T00:00:00Z", p.changed) }))
            })),
            "MusicAlbum" => {
                let mut albums: Vec<u8> = shelf.tracks.iter().map(|t| t.album).collect();
                albums.dedup();
                all.extend(albums.into_iter().map(|n| {
                    let id = album_id(n);
                    (id, json!({ "Id": id, "Type": "MusicAlbum", "Name": format!("Album {n}"),
                        "AlbumArtists": [{ "Id": self::id(3, 1), "Name": "Artist" }],
                        "DateCreated": "2024-01-01T00:00:00Z", "UserData": user(&id) }))
                }));
            }
            "MusicArtist" => {
                let id = self::id(3, 1);
                all.push((id, json!({ "Id": id, "Type": "MusicArtist", "Name": "Artist", "UserData": user(&id) })));
            }
            _ => {}
        }
    }
    if kinds == "Audio" {
        all.extend(shelf.more.iter().map(|n| {
            let mut id = self::id(8, 0);
            id.0[1..3].copy_from_slice(&n.to_be_bytes());
            (
                id,
                json!({ "Id": id, "Type": "Audio", "Name": format!("More {n}") }),
            )
        }));
    }
    if delta {
        all.retain(|(id, _)| shelf.changed.contains(id));
    }
    let number = |key: &str| query.get(key).and_then(|v| v.parse::<usize>().ok());
    let total = all.len();
    let page: Vec<Value> = all
        .into_iter()
        .skip(number("StartIndex").unwrap_or(0))
        .take(number("Limit").unwrap_or(usize::MAX))
        .map(|(_, item)| item)
        .collect();
    json!({ "Items": page, "TotalRecordCount": total, "StartIndex": number("StartIndex").unwrap_or(0) })
}

#[derive(Default)]
pub struct Events(pub Mutex<Vec<Event>>);

impl Observer for Events {
    fn event(&self, event: Event) {
        self.0.lock().push(event);
    }
}

pub struct App {
    pub core: Arc<Core>,
    pub sim: Arc<sim::SimBackend>,
    pub server: Arc<Server>,
    pub events: Arc<Events>,
    pub mock: MockServer,
    pub dir: tempfile::TempDir,
    pub runtime: Runtime,
    forgotten: AtomicUsize,
}

pub fn headphones() -> DeviceInfo {
    DeviceInfo {
        id: DeviceId("hdb630".into()),
        name: "HDB 630".into(),
        transport: Transport::Usb,
        formats: sim::HDB_630_USB.to_vec(),
    }
}

pub fn speakers() -> DeviceInfo {
    DeviceInfo {
        id: DeviceId("BuiltInSpeakerDevice".into()),
        name: "MacBook Pro Speakers".into(),
        transport: Transport::BuiltIn,
        formats: sim::HDB_630_USB.to_vec(),
    }
}

/// `(album, frames)` for each track, numbered from 1.
pub fn app(tracks: &[(u8, usize)]) -> App {
    let runtime = Runtime::new().unwrap();
    let shelf = Shelf {
        tracks: tracks
            .iter()
            .zip(1..)
            .map(|(&(album, frames), number)| FakeTrack {
                number,
                album,
                file: wav(&samples(number, frames)),
                frames,
                gain_db: None,
            })
            .collect(),
        ..Shelf::default()
    };
    let server = Arc::new(Server {
        shelf: Mutex::new(shelf),
        online: AtomicBool::new(true),
        hook: Mutex::new(None),
        slow: Mutex::new(None),
        impostor: AtomicBool::new(false),
    });
    let mock = runtime.block_on(async {
        let mock = MockServer::start().await;
        Mock::given(any())
            .respond_with(Answer(server.clone()))
            .mount(&mock)
            .await;
        mock
    });
    let dir = tempfile::tempdir().unwrap();
    let sim = sim::SimBackend::new(vec![speakers(), headphones()]);
    let events = Arc::new(Events::default());
    let core = Arc::new(new_core(&dir, &sim, &events));
    let app = App {
        core,
        sim,
        server,
        events,
        mock,
        dir,
        runtime,
        forgotten: AtomicUsize::new(0),
    };
    app.core.open(app.account()).unwrap();
    app.until("the library is read", || {
        app.core.sync_phase() == lyre_core::SyncPhase::UpToDate
    });
    app
}

pub fn credentials() -> Credentials {
    Credentials {
        device_id: "test".into(),
        device_name: "Test".into(),
        version: "0".into(),
    }
}

pub fn new_core(dir: &tempfile::TempDir, sim: &Arc<sim::SimBackend>, events: &Arc<Events>) -> Core {
    let config = CoreConfig {
        data_dir: dir.path().join("data"),
        cache_dir: dir.path().join("cache"),
        cache_bytes: 1 << 30,
        credentials: credentials(),
        backend: sim.clone(),
    };
    Core::new(config, events.clone()).unwrap()
}

impl App {
    pub fn account(&self) -> Account {
        Account {
            server_url: self.mock.uri(),
            server_id: "server".into(),
            user_id: id(9, 9),
            user_name: "test".into(),
            token: "secret".into(),
        }
    }

    /// Quits and starts again with the same files.
    pub fn restart(&mut self) {
        self.core.close();
        self.core = Arc::new(new_core(&self.dir, &self.sim, &self.events));
        self.core.open(self.account()).unwrap();
    }

    pub fn until(&self, what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(
                Instant::now() < end,
                "never happened: {what}. Events: {:?}",
                self.events.0.lock()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Lets the headphones play until `done`, far faster than real time.
    pub fn play_until(&self, what: &str, done: impl Fn() -> bool) {
        self.until(what, || {
            self.sim.run(512, 512);
            done()
        });
    }

    pub fn playback(&self) -> Playback {
        self.core.playback().expect("signed in")
    }

    pub fn now(&self) -> Option<ItemId> {
        self.playback().now.map(|n| n.track.id)
    }

    /// Leaves everything so far out of `heard`.
    pub fn forget(&self) {
        let all: usize = self.sim.recordings().iter().map(|r| r.samples.len()).sum();
        self.forgotten.store(all, Ordering::SeqCst);
    }

    /// Everything the headphones were given, as the 16-bit samples it came
    /// from. Silence is left out: the tracks have no silent frame.
    pub fn heard(&self) -> Vec<i16> {
        self.sim
            .recordings()
            .iter()
            .flat_map(|r| &r.samples)
            .skip(self.forgotten.load(Ordering::SeqCst))
            .map(|s| (s * 32768.0) as i16)
            .collect::<Vec<_>>()
            .chunks_exact(2)
            .filter(|frame| *frame != [0, 0])
            .flatten()
            .copied()
            .collect()
    }

    pub fn posts(&self, path: &str) -> Vec<Value> {
        let shelf = self.server.shelf.lock();
        shelf
            .posts
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, body)| body.clone())
            .collect()
    }

    pub fn failures(&self) -> Vec<String> {
        let events = self.events.0.lock();
        events
            .iter()
            .filter_map(|e| {
                if let Event::Failed(what) = e {
                    Some(what.clone())
                } else {
                    None
                }
            })
            .collect()
    }
}
