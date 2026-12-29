//! Rows for tests: single ones by hand, and a whole seeded library shaped like
//! a real one.
#![allow(dead_code, clippy::unwrap_used)]

use lyre_library::{Batch, Filter, Library, Query, Sort};
use lyre_model::{
    Album, Artist, ArtistRef, AudioFormat, Codec, ItemId, Playlist, PlaylistEntry, Track, UserData,
};

/// The same number gives different ids for a track, an album and so on.
pub fn id(kind: u8, n: u64) -> ItemId {
    let mut rng = Rng(u64::from(kind) << 56 | n);
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&rng.next().to_le_bytes());
    bytes[8..].copy_from_slice(&rng.next().to_le_bytes());
    ItemId(bytes)
}

pub fn track_id(n: u64) -> ItemId {
    id(1, n)
}

pub fn album_id(n: u64) -> ItemId {
    id(2, n)
}

pub fn artist_id(name: &str) -> ItemId {
    id(
        3,
        name.bytes()
            .fold(7, |h, b| h * 31 % 0xff_ffff_ffff + u64::from(b)),
    )
}

pub fn playlist_id(n: u64) -> ItemId {
    id(4, n)
}

pub fn credit(name: &str) -> ArtistRef {
    ArtistRef {
        id: Some(artist_id(name)),
        name: name.into(),
    }
}

pub fn flac(sample_rate: u32, bits: u8) -> AudioFormat {
    AudioFormat {
        codec: Codec::Flac,
        container: "flac".into(),
        sample_rate,
        bits: Some(bits),
        channels: 2,
        bitrate: Some(900_000),
    }
}

pub fn mp3() -> AudioFormat {
    AudioFormat {
        codec: Codec::Mp3,
        container: "mp3".into(),
        sample_rate: 44_100,
        bits: None,
        channels: 2,
        bitrate: Some(320_000),
    }
}

pub fn track(n: u64, title: &str, artist: &str) -> Track {
    Track {
        id: track_id(n),
        title: title.into(),
        album_id: None,
        album: String::new(),
        artists: vec![credit(artist)],
        album_artists: vec![credit(artist)],
        disc: Some(1),
        number: Some(n as u32),
        year: None,
        genres: Vec::new(),
        duration_ms: 200_000,
        format: Some(flac(44_100, 16)),
        size: Some(30_000_000),
        gain_db: Some(-6.5),
        image_tag: None,
        has_lyrics: false,
        added_at: 1_700_000_000 + n as i64,
        user: UserData::default(),
    }
}

pub fn album(n: u64, title: &str, artist: &str) -> Album {
    Album {
        id: album_id(n),
        title: title.into(),
        artists: vec![credit(artist)],
        year: None,
        genres: Vec::new(),
        gain_db: None,
        image_tag: None,
        blurhash: None,
        added_at: 1_700_000_000 + n as i64,
        user: UserData::default(),
    }
}

pub fn artist(name: &str) -> Artist {
    Artist {
        id: artist_id(name),
        name: name.into(),
        image_tag: None,
        blurhash: None,
        user: UserData::default(),
    }
}

pub fn playlist(n: u64, name: &str) -> Playlist {
    Playlist {
        id: playlist_id(n),
        name: name.into(),
        image_tag: None,
        changed_at: Some(1_700_000_000),
    }
}

pub fn entry(entry_id: &str, track: u64) -> PlaylistEntry {
    PlaylistEntry {
        entry_id: entry_id.into(),
        track_id: track_id(track),
    }
}

pub fn of_tracks(tracks: Vec<Track>) -> Batch {
    Batch {
        tracks,
        ..Batch::default()
    }
}

pub fn by(sort: Sort) -> Query {
    Query {
        sort,
        descending: false,
        filter: Filter::default(),
    }
}

pub fn titles(tracks: &[Track]) -> Vec<&str> {
    tracks.iter().map(|t| t.title.as_str()).collect()
}

pub fn open() -> (tempfile::TempDir, Library) {
    let folder = tempfile::tempdir().unwrap();
    let library = Library::open(&folder.path().join("library.db")).unwrap();
    (folder, library)
}

/// SplitMix64: the same library on every run and every machine.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ z >> 31
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    /// Small numbers far more often than large ones, the way words, genres
    /// and artists are used.
    pub fn skewed(&mut self, n: usize) -> usize {
        let u = self.next() as f64 / u64::MAX as f64;
        ((n as f64 + 1.0).powf(u) - 1.0) as usize % n
    }
}

pub struct Synthetic {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub tracks: Vec<Track>,
}

const COMMON: &str = "the of love you a i and in to my me on night time life heart for world \
    all blue day home no we up down dream light live black girl man song one your with is \
    good fire rain sun away it be dance never baby gone back be summer moon way sky don't \
    little city road star river again more over under into black white red gold lost find";
const ODD: [&str; 12] = [
    "Кино",
    "Молчат Дома",
    "東京事変",
    "きゃりーぱみゅぱみゅ",
    "!!!",
    "2Pac",
    "10cc",
    "Ólafur Arnalds",
    "Édith Piaf",
    "AC/DC",
    "Sigur Rós",
    "Mötley Crüe",
];

/// A word that stays the same for a number, and looks like one.
fn word(n: usize) -> String {
    let common: Vec<&str> = COMMON.split_whitespace().collect();
    if let Some(word) = common.get(n) {
        return (*word).into();
    }
    let mut rng = Rng(n as u64);
    let syllables = 1 + rng.below(3);
    let mut out = String::new();
    for _ in 0..=syllables {
        out.push(b"bcdfghjklmnprstvwz"[rng.below(18)].into());
        out.push(b"aaeeiioouy"[rng.below(10)].into());
    }
    if rng.chance(8) {
        out = out.replace('o', "ö").replace('e', "é");
    }
    out
}

fn name(rng: &mut Rng, most_words: usize) -> String {
    let mut words = Vec::new();
    for _ in 0..=rng.below(most_words) {
        let word = word(rng.skewed(20_000));
        let mut chars = word.chars();
        let first = chars.next().unwrap().to_uppercase();
        words.push(first.chain(chars).collect::<String>());
    }
    if rng.chance(4) {
        words.push(format!("No. {}", 1 + rng.below(40)));
    }
    words.join(" ")
}

fn user(rng: &mut Rng) -> UserData {
    let played = rng.chance(30);
    UserData {
        favorite: rng.chance(4),
        play_count: if played {
            1 + rng.skewed(200) as u32
        } else {
            0
        },
        last_played: played.then(|| 1_600_000_000 + rng.below(100_000_000) as i64),
    }
}

fn genres(rng: &mut Rng) -> Vec<String> {
    let mut genres: Vec<String> = (0..1 + rng.below(3))
        .map(|_| format!("Genre {}", rng.skewed(250)))
        .collect();
    genres.dedup();
    genres
}

fn format(rng: &mut Rng) -> Option<AudioFormat> {
    Some(match rng.below(100) {
        0 => return None,
        1..=22 => mp3(),
        23..=77 => flac(44_100, 16),
        78..=88 => flac(44_100, 24),
        89..=92 => flac(48_000, 24),
        _ => flac(96_000, 24),
    })
}

/// Albums and their tracks come in the order they were added, which is the
/// order a sync asks for.
pub fn synthetic(tracks: usize, albums: usize, artists: usize) -> Synthetic {
    let mut rng = Rng(42);
    let mut names: Vec<String> = vec!["Various Artists".into()];
    names.extend(ODD.map(Into::into));
    while names.len() < artists {
        let mut name = name(&mut rng, 3);
        if rng.chance(15) {
            name = format!("The {name}");
        }
        if names.contains(&name) {
            name = format!("{name} {}", names.len());
        }
        names.push(name);
    }
    let mut out = Synthetic {
        artists: names.iter().map(|n| artist(n)).collect(),
        albums: Vec::with_capacity(albums),
        tracks: Vec::with_capacity(tracks),
    };
    for artist in &mut out.artists {
        artist.user = user(&mut rng);
    }
    let blurhash = "LEHV6nWB2yk8pyo0adR*.7kCMdnj";
    for a in 0..albums {
        // Compilations, the prolific few, and everybody else.
        let main = match rng.below(100) {
            0..4 => 0,
            4..30 => rng.skewed(artists),
            _ => rng.below(artists),
        };
        let mut album = album(a as u64, &name(&mut rng, 4), &names[main]);
        album.year = (!rng.chance(3)).then(|| 1955 + 70 - rng.skewed(70) as i32);
        album.genres = genres(&mut rng);
        album.gain_db = rng.chance(68).then_some(-7.25);
        album.image_tag = Some(format!("{:032x}", rng.next()));
        album.blurhash = Some(blurhash.into());
        album.added_at = 1_500_000_000 + a as i64 * 9_000;
        album.user = user(&mut rng);
        let format = format(&mut rng);
        let from = tracks * a / albums;
        let to = tracks * (a + 1) / albums;
        for n in from..to {
            let mut track = track(n as u64, &name(&mut rng, 5), &names[main]);
            if main == 0 || rng.chance(10) {
                let guest = credit(&names[rng.below(artists)]);
                if main == 0 {
                    track.artists = vec![guest];
                } else {
                    track.artists.push(guest);
                }
            }
            track.album_id = Some(album.id);
            track.album = album.title.clone();
            track.number = Some((n - from + 1) as u32);
            track.year = album.year;
            track.genres.clone_from(&album.genres);
            track.duration_ms = 90_000 + rng.below(300_000) as u64;
            track.format.clone_from(&format);
            track.gain_db = Some(-(rng.below(120) as f32) / 10.0);
            track.image_tag.clone_from(&album.image_tag);
            track.has_lyrics = rng.chance(66);
            track.added_at = album.added_at + (n - from) as i64;
            track.user = user(&mut rng);
            out.tracks.push(track);
        }
        out.albums.push(album);
    }
    out
}

/// Page by page, in the order a first sync does it.
pub fn import(library: &Library, from: &Synthetic, page: usize) {
    for albums in from.albums.chunks(page) {
        let albums = albums.to_vec();
        library
            .apply(&Batch {
                albums,
                ..Batch::default()
            })
            .unwrap();
    }
    for artists in from.artists.chunks(page) {
        let artists = artists.to_vec();
        library
            .apply(&Batch {
                artists,
                ..Batch::default()
            })
            .unwrap();
    }
    for tracks in from.tracks.chunks(page) {
        library.apply(&of_tracks(tracks.to_vec())).unwrap();
    }
}
