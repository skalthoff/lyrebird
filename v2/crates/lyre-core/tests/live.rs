//! Plays real files from a real server through the simulated headphones, and
//! compares what they are given with the checksum inside each FLAC file.
//!
//! ```text
//! LYREBIRD_TEST_SERVER=… LYREBIRD_TEST_USER=… LYREBIRD_TEST_PASSWORD=… \
//!     cargo test --release -p lyre-core --test live -- --ignored --nocapture
//! ```
//!
//! It reads the whole library, and the account's play counts go up.

#![allow(clippy::unwrap_used)]

mod common;

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use common::{Events, headphones, new_core, speakers};
use lyre_core::core::{Core, Event};
use lyre_core::player::{Command, Verdict};
use lyre_core::{Repeat, SyncPhase};
use lyre_engine::{PlayState, sim};
use lyre_library::{Filter, Kind, Query, Sort};
use lyre_model::{Codec, ItemId, Track};
use lyre_server::Client;
use md5::{Digest, Md5};

/// What a FLAC file says about its own audio.
struct StreamInfo {
    frames: usize,
    md5: [u8; 16],
}

struct Live {
    core: std::sync::Arc<Core>,
    sim: std::sync::Arc<sim::SimBackend>,
    events: std::sync::Arc<Events>,
    client: Client,
    runtime: tokio::runtime::Runtime,
}

impl Live {
    fn play(&self, tracks: Vec<ItemId>) {
        self.core
            .command(Command::Play {
                tracks,
                start: 0,
                shuffle: Some(false),
            })
            .unwrap();
    }

    /// Runs the headphones until `done`, or fails after two minutes.
    fn run_until(&self, what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(120);
        while !done() {
            assert!(Instant::now() < end, "never happened: {what}");
            self.sim.run(4096, 512);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn state(&self) -> PlayState {
        self.core.playback().unwrap().state
    }

    fn failures(&self) -> Vec<String> {
        let events = self.events.0.lock();
        events
            .iter()
            .filter_map(|e| match e {
                Event::Failed(what) => Some(what.clone()),
                _ => None,
            })
            .collect()
    }

    /// None for a file that doesn't start with a plain FLAC header, or that
    /// was written without a checksum.
    fn stream_info(&self, track: ItemId) -> Option<StreamInfo> {
        let mut request = reqwest::Client::new()
            .get(self.client.stream_url(track))
            .header("Range", "bytes=0-41");
        for (name, value) in self.client.authorization_headers() {
            request = request.header(name, value);
        }
        let head = self
            .runtime
            .block_on(async { request.send().await?.error_for_status()?.bytes().await })
            .unwrap();
        let info = head.strip_prefix(b"fLaC")?.get(4..38)?;
        let packed = u64::from_be_bytes(info[10..18].try_into().unwrap());
        let md5: [u8; 16] = info[18..34].try_into().unwrap();
        let frames = usize::try_from(packed & 0xF_FFFF_FFFF).unwrap();
        (frames > 0 && md5 != [0; 16]).then_some(StreamInfo { frames, md5 })
    }
}

fn checksum(samples: &[f32], bits: u8) -> [u8; 16] {
    let scale = f64::from(1u32 << (bits - 1));
    let bytes = usize::from(bits / 8);
    let mut md5 = Md5::new();
    let mut packed = Vec::with_capacity(4096 * bytes);
    for block in samples.chunks(4096) {
        packed.clear();
        for sample in block {
            #[allow(clippy::cast_possible_truncation)]
            let whole = (f64::from(*sample) * scale) as i32;
            packed.extend(&whole.to_le_bytes()[..bytes]);
        }
        md5.update(&packed);
    }
    md5.finalize().into()
}

fn setting(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name}"))
}

fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = work();
    println!("{what}: {:.1?}", start.elapsed());
    result
}

fn all_tracks(core: &Core) -> Vec<Track> {
    let library = core.library().unwrap();
    let query = Query {
        sort: Sort::Name,
        descending: false,
        filter: Filter::default(),
    };
    let ids = library.track_ids(&query).unwrap();
    ids.chunks(5000)
        .flat_map(|some| library.tracks_by_id(some).unwrap())
        .collect()
}

#[test]
#[ignore = "needs a server; see the top of this file"]
fn real_files_arrive_bit_for_bit() {
    let dir = tempfile::tempdir().unwrap();
    let sim = sim::SimBackend::new(vec![speakers(), headphones()]);
    let events = std::sync::Arc::new(Events::default());
    let core = std::sync::Arc::new(new_core(&dir, &sim, &events));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let account = runtime
        .block_on(core.sign_in(
            &setting("LYREBIRD_TEST_SERVER"),
            &setting("LYREBIRD_TEST_USER"),
            &setting("LYREBIRD_TEST_PASSWORD"),
        ))
        .unwrap();
    core.open(account.clone()).unwrap();
    let client = Client::new(account, common::credentials()).unwrap();
    let live = Live {
        core,
        sim,
        events,
        client,
        runtime,
    };

    timed("import", || {
        let end = Instant::now() + Duration::from_secs(900);
        while live.core.sync_phase() != SyncPhase::UpToDate {
            assert!(Instant::now() < end, "{:?}", live.core.sync_phase());
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let library = live.core.library().unwrap();
    for kind in [Kind::Track, Kind::Album, Kind::Artist, Kind::Playlist] {
        let count = library.count(kind, &Filter::default()).unwrap();
        println!("{kind:?}: {count}");
        assert!(count > 0);
    }
    let tracks = timed("read every track back", || all_tracks(&live.core));
    for text in ["love", "the", "bj", "beyonce halo", "zzzzqq"] {
        let found = timed(&format!("search {text:?}"), || {
            library.search(text, 20).unwrap()
        });
        println!(
            "  {} tracks, {} albums",
            found.tracks.len(),
            found.albums.len()
        );
    }

    bit_exact_albums(&live, &tracks);
    every_format(&live, &tracks);
}

/// One short album for each format the headphones take unchanged.
fn bit_exact_albums(live: &Live, tracks: &[Track]) {
    let mut albums: HashMap<ItemId, Vec<&Track>> = HashMap::new();
    for track in tracks {
        if let Some(album) = track.album_id {
            albums.entry(album).or_default().push(track);
        }
    }
    for (rate, bits) in [(44_100, 16), (48_000, 24), (96_000, 24)] {
        let suits = |t: &&Track| {
            t.format.as_ref().is_some_and(|f| {
                f.codec == Codec::Flac
                    && f.sample_rate == rate
                    && f.bits == Some(bits)
                    && f.channels == 2
            })
        };
        let length = |album: &[&Track]| album.iter().map(|t| t.duration_ms).sum::<u64>();
        let mut candidates: Vec<_> = albums
            .values()
            .filter(|a| (2..=4).contains(&a.len()) && a.iter().all(suits))
            .filter(|a| (60_000..900_000).contains(&length(a)))
            .collect();
        candidates.sort_by_key(|a| (length(a), a[0].id.0));
        let checkable = candidates.into_iter().take(10).find_map(|album| {
            let id = album[0].album_id?;
            let tracks = live.core.library().unwrap().album_tracks(id).unwrap();
            let infos: Option<Vec<_>> = tracks.iter().map(|t| live.stream_info(t.id)).collect();
            Some((tracks, infos?))
        });
        let Some((tracks, infos)) = checkable else {
            println!("{bits}/{rate}: no short album with checksums");
            continue;
        };

        let opened = live.sim.recordings().len();
        live.play(tracks.iter().map(|t| t.id).collect());
        live.run_until("it plays", || live.state() == PlayState::Playing);
        assert_eq!(live.core.signal_path().unwrap().verdict, Verdict::BitExact);
        live.run_until("the album ends", || live.state() == PlayState::Stopped);
        assert_eq!(live.failures(), Vec::<String>::new());

        let recordings = live.sim.recordings().split_off(opened);
        let [recording] = &recordings[..] else {
            panic!("{} streams were opened for one album", recordings.len());
        };
        assert_eq!(
            (recording.format.sample_rate, recording.format.bits),
            (rate, bits)
        );
        let mut rest = &recording.samples[..];
        for (track, info) in tracks.iter().zip(&infos) {
            assert!(
                rest.len() >= info.frames * 2,
                "{} was cut short",
                track.title
            );
            let (own, after) = rest.split_at(info.frames * 2);
            assert_eq!(checksum(own, bits), info.md5, "{} differs", track.title);
            rest = after;
        }
        assert!(rest.iter().all(|s| *s == 0.0), "sound after the end");
        println!("{bits}/{rate}: {} tracks, every sample equal", tracks.len());
    }
}

/// Compressed data taken for samples: loud, and no sample has anything to do
/// with the one before it.
fn is_noise(stereo: &[f32]) -> bool {
    let left: Vec<f64> = stereo.iter().step_by(2).map(|s| f64::from(*s)).collect();
    let power = left.iter().map(|s| s * s).sum::<f64>();
    let alike = left.windows(2).map(|w| w[0] * w[1]).sum::<f64>();
    power > 0.05 * left.len() as f64 && alike < 0.3 * power
}

/// Five seconds of one file of each kind in the library.
fn every_format(live: &Live, tracks: &[Track]) {
    let mut kinds: BTreeMap<String, (usize, &Track)> = BTreeMap::new();
    for track in tracks {
        let kind = track.format.as_ref().map_or_else(
            || "not probed".to_owned(),
            |f| {
                let bits = f.bits.map_or(String::new(), |b| format!(" {b} bit"));
                format!(
                    "{:?} in {} {} Hz{bits} {} ch",
                    f.codec, f.container, f.sample_rate, f.channels
                )
            },
        );
        kinds.entry(kind).or_insert((0, track)).0 += 1;
    }
    live.core.command(Command::Repeat(Repeat::Off)).unwrap();
    let mut failed = 0;
    for (kind, (count, track)) in &kinds {
        let before = live.failures().len();
        live.play(vec![track.id]);
        live.run_until(kind, || {
            let playback = live.core.playback().unwrap();
            let current = playback
                .now
                .as_ref()
                .is_some_and(|n| n.track.id == track.id);
            live.failures().len() > before
                || current && playback.position > Duration::from_secs(5)
                || current && playback.position > Duration::from_millis(track.duration_ms / 2)
        });
        let failures = live.failures().split_off(before);
        println!(
            "{count:>7} × {kind}: {}",
            failures.first().map_or("plays", |f| f)
        );
        failed += if failures.is_empty() { 0 } else { *count };
        let recordings = live.sim.recordings();
        let heard = &recordings.last().unwrap().samples;
        let heard = &heard[heard.len().saturating_sub(100_000)..];
        assert!(!is_noise(heard), "{kind} is noise");
    }
    // Every large library has a few files that can't be played.
    assert!(failed * 500 < tracks.len(), "{failed} tracks don't play");
}
