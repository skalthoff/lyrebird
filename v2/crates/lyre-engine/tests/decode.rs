//! Every codec against known samples: length, join and exact seeking.

#![allow(clippy::disallowed_types, clippy::unwrap_used)]

mod common;

use common::{files, fixture, full_scale, noise, source, tones};
use lyre_engine::decode::{DecodeError, Decoder};
use md5::{Digest, Md5};

fn open(bytes: Vec<u8>, extension: &str) -> Decoder {
    Decoder::open(source(bytes), Some(extension)).unwrap()
}

fn rest(decoder: &mut Decoder) -> Vec<f64> {
    let mut out = Vec::new();
    while decoder.next(&mut out).unwrap() > 0 {}
    out
}

fn decode(name: &str) -> Vec<f64> {
    let mut decoder = open(fixture(name), name.rsplit('.').next().unwrap());
    let all = rest(&mut decoder);
    if let Some(total) = decoder.total_frames() {
        assert_eq!(all.len() as u64 / 2, total, "{name}");
    }
    all
}

fn integers(samples: &[f64], bits: u32) -> Vec<i32> {
    let scale = f64::from(1u32 << (bits - 1));
    let whole = samples.iter().map(|s| {
        let value = s * scale;
        assert_eq!(value.fract(), 0.0);
        value as i32
    });
    whole.collect()
}

#[test]
fn lossless_files_give_back_the_exact_integers() {
    let quiet = noise(12_000, 300);
    let (first, second) = quiet.split_at(2 * 5011);
    let deep = noise(9_000, 40_000);
    for (name, bits, expected) in [
        ("a.flac", 16, first),
        ("b.flac", 16, second),
        ("a.alac.m4a", 16, first),
        ("b.alac.m4a", 16, second),
        ("deep.flac", 24, &deep[..]),
        ("deep.alac.m4a", 24, &deep[..]),
    ] {
        let decoder = open(fixture(name), name.rsplit('.').next().unwrap());
        assert_eq!(decoder.format().bits, Some(bits as u8), "{name}");
        let rate = if bits == 24 { 96_000 } else { 44_100 };
        assert_eq!(decoder.format().sample_rate, rate, "{name}");
        assert_eq!(decoder.total_frames(), Some(expected.len() as u64 / 2));
        assert!(integers(&decode(name), bits) == expected, "{name}");
    }
}

/// The checksum was written by the encoder that made the file.
#[test]
fn flac_matches_its_own_checksum() {
    for (name, bits) in [("a.flac", 16u32), ("deep.flac", 24)] {
        let bytes = fixture(name);
        let mut hash = Md5::new();
        for sample in integers(&decode(name), bits) {
            hash.update(&sample.to_le_bytes()[..bits as usize / 8]);
        }
        assert_eq!(hash.finalize()[..], bytes[26..42], "{name}");
    }
}

#[test]
fn lossy_halves_have_the_right_length_and_join_without_a_click() {
    for (codec, rate) in [("mp3", 44_100), ("aac.m4a", 44_100), ("opus", 48_000)] {
        if codec == "opus" && !cfg!(feature = "opus") {
            continue;
        }
        let mut joined = decode(&format!("a.{codec}"));
        assert_eq!(joined.len(), 2 * 20_011, "{codec}");
        joined.extend(decode(&format!("b.{codec}")));
        assert_eq!(joined.len(), 2 * 50_100, "{codec}");

        // A frame too many or too few would shift the second half and show up
        // as an error all the way to the end.
        let expected = tones(50_100, rate);
        let error = |frames: std::ops::Range<usize>| {
            let range = 2 * frames.start..2 * frames.end;
            joined[range.clone()]
                .iter()
                .zip(&expected[range])
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f64::max)
        };
        assert!(error(2_000..18_000) < 0.02, "{codec} first half");
        assert!(error(24_000..48_000) < 0.02, "{codec} second half");
        // Each half was encoded alone, so its edge is less exact, but a gap or
        // an untrimmed delay would be off by the whole amplitude.
        let join = error(19_900..20_200);
        assert!(join < 0.15, "{codec} join is off by {join}");
    }
}

#[test]
fn seeking_lands_on_the_exact_frame() {
    // Lossless and PCM must match to the bit. The others carry state from one
    // packet to the next, which settles before the frame asked for.
    let long = common::full_scale(40_000, 16, 1);
    for (name, bytes, tolerance) in [
        ("made.wav", files::wav(&long, 44_100, 16), 0.0),
        ("made.flac", files::flac(&long, 44_100, 16), 0.0),
        ("deep.flac", fixture("deep.flac"), 0.0),
        ("b.alac.m4a", fixture("b.alac.m4a"), 0.0),
        ("deep.fragments.mp4", fixture("deep.fragments.mp4"), 0.0),
        ("long.mp3", fixture("long.mp3"), 1e-6),
        ("long.aac.m4a", fixture("long.aac.m4a"), 1e-6),
        ("long.aac", fixture("long.aac"), 1e-6),
        ("long.ogg", fixture("long.ogg"), 1e-6),
        ("long.opus", fixture("long.opus"), 0.02),
    ] {
        if name == "long.opus" && !cfg!(feature = "opus") {
            continue;
        }
        let mut decoder = open(bytes, name.rsplit('.').next().unwrap());
        let whole = rest(&mut decoder);
        let total = whole.len() as u64 / 2;
        // Back and forth, with the edges.
        for goal in [
            total / 2,
            1,
            total - 1,
            0,
            total / 3 + 7,
            total - 700,
            total / 5,
            4096,
        ] {
            let landed = decoder.seek(goal).unwrap();
            assert_eq!(landed, goal, "{name}");
            let after = rest(&mut decoder);
            let expected = &whole[2 * goal as usize..];
            assert_eq!(after.len(), expected.len(), "{name} from {goal}");
            let off = after
                .iter()
                .zip(expected)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f64::max);
            assert!(off <= tolerance, "{name} from {goal} is off by {off}");
        }
    }
}

#[test]
fn seeking_past_the_end_lands_at_the_end() {
    for name in ["a.flac", "long.mp3", "long.aac", "long.ogg"] {
        let mut decoder = open(fixture(name), name.rsplit('.').next().unwrap());
        let total = rest(&mut decoder).len() as u64 / 2;
        assert_eq!(decoder.seek(total + 50_000).unwrap(), total, "{name}");
        assert_eq!(decoder.next(&mut Vec::new()).unwrap(), 0, "{name}");
        // And it is not stuck there.
        assert_eq!(decoder.seek(10).unwrap(), 10, "{name}");
        assert_eq!(rest(&mut decoder).len() as u64 / 2, total - 10, "{name}");
    }
}

/// Adds the element that carries HE-AAC's upper band to every packet, as an
/// encoder does that doesn't announce it in the header.
fn hide_sbr(adts: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = adts;
    while rest.len() > 7 {
        let size =
            usize::from(rest[3] & 3) << 11 | usize::from(rest[4]) << 3 | usize::from(rest[5]) >> 5;
        let (frame, after) = rest.split_at(size);
        rest = after;
        let mut bits: Vec<u8> = frame[7..]
            .iter()
            .flat_map(|byte| (0..8).rev().map(move |i| byte >> i & 1))
            .collect();
        // The end marker is the last three ones; only zeros follow.
        while bits.last() == Some(&0) {
            bits.pop();
        }
        bits.truncate(bits.len() - 3);
        let mut put = |value: u32, count: u32| {
            bits.extend((0..count).rev().map(|i| (value >> i & 1) as u8));
        };
        put(6, 3);
        put(15, 4);
        put(20 - 14, 8);
        put(0xD, 4);
        (0..39).for_each(|i| put(i * 7 % 16, 4));
        put(7, 3);
        let payload = bits.chunks(8).map(|b| {
            b.iter()
                .enumerate()
                .fold(0, |v, (i, bit)| v | bit << (7 - i))
        });
        let payload: Vec<u8> = payload.collect();
        let size = payload.len() + 7;
        let mut header = frame[..7].to_vec();
        header[3] = header[3] & !3 | (size >> 11) as u8;
        header[4] = (size >> 3) as u8;
        header[5] = header[5] & 0x1F | (size << 5) as u8;
        out.extend(header);
        out.extend(payload);
    }
    out
}

#[test]
fn he_aac_that_only_shows_inside_the_packets_is_refused() {
    let plain = fixture("long.aac");
    let hidden = hide_sbr(&plain);
    match Decoder::open(source(hidden), Some("aac")) {
        Err(DecodeError::Unsupported(what)) => assert_eq!(what, "HE-AAC"),
        Err(other) => panic!("{other}"),
        Ok(_) => panic!("played at half its bandwidth"),
    }
    // Ordinary AAC with fill elements of its own still plays.
    assert!(Decoder::open(source(plain), Some("aac")).is_ok());
}

#[test]
fn more_than_two_channels_fold_down_and_are_not_called_exact() {
    // Six channels, one of them sounding at a time.
    let mut wav = files::wav(&[0; 2 * 3 * 6], 48_000, 16);
    wav[22] = 6;
    wav[32] = 12;
    for channel in 0..6 {
        let at = 44 + channel * 12 + channel * 2;
        wav[at..at + 2].copy_from_slice(&16_384i16.to_le_bytes());
    }
    let mut decoder = open(wav, "wav");
    assert_eq!(decoder.format().bits, None);
    let heard: Vec<[bool; 2]> = rest(&mut decoder)
        .chunks(2)
        .map(|f| [f[0] > 0.05, f[1] > 0.05])
        .collect();
    let (left, right, both, none) = ([true, false], [false, true], [true, true], [false, false]);
    assert_eq!(heard, [left, right, both, none, left, right]);
}

/// Tells a file in fragments how long all of them are together.
fn with_total(mut file: Vec<u8>, ticks: u32) -> Vec<u8> {
    let at = |file: &[u8], name: &[u8]| file.windows(4).position(|w| w == name).unwrap();
    let per_second = at(&file, b"mvhd") + 16;
    file[per_second..per_second + 4].copy_from_slice(&96_000u32.to_be_bytes());
    let body = at(&file, b"mvex") + 4;
    let mut inside = 16u32.to_be_bytes().to_vec();
    inside.extend(b"mehd\0\0\0\0");
    inside.extend(ticks.to_be_bytes());
    file.splice(body..body, inside);
    for name in [b"mvex", b"moov"] {
        let size = at(&file, name) - 4;
        let old = u32::from_be_bytes(file[size..size + 4].try_into().unwrap());
        file[size..size + 4].copy_from_slice(&(old + 16).to_be_bytes());
    }
    file
}

/// Such a file's own header counts no samples at all.
#[test]
fn flac_in_a_fragmented_mp4_plays_whole() {
    let deep = noise(9_000, 40_000);
    let plain = fixture("deep.fragments.mp4");
    let mut decoder = open(plain.clone(), "m4a");
    assert_eq!(decoder.format().bits, Some(24));
    assert_eq!(decoder.total_frames(), None);
    assert!(integers(&rest(&mut decoder), 24) == deep);

    let mut decoder = open(with_total(plain, 9_000), "m4a");
    assert_eq!(decoder.total_frames(), Some(9_000));
    assert!(integers(&rest(&mut decoder), 24) == deep);
}

/// A WAV header around `body`, with a chunk before the format as some have.
fn riff(tag: u16, body: &[u8], size: u32) -> Vec<u8> {
    let mut file = b"RIFF\xff\xff\xff\x7fWAVEJUNK\x03\0\0\0abc\0fmt \x10\0\0\0".to_vec();
    file.extend(tag.to_le_bytes());
    file.extend([2, 0]);
    file.extend(44_100u32.to_le_bytes());
    file.extend(176_400u32.to_le_bytes());
    file.extend([4, 0, 16, 0]);
    file.extend(b"data");
    file.extend(size.to_le_bytes());
    file.extend(body);
    file
}

#[test]
fn an_mp3_inside_a_wav_file_plays_like_the_mp3() {
    let mp3 = fixture("long.mp3");
    let mut bare = open(mp3.clone(), "mp3");
    let (whole, total) = (rest(&mut bare), bare.total_frames());
    let size = mp3.len() as u32;
    let mut followed = riff(0x55, &mp3, size);
    followed.extend(b"LIST\x04\0\0\0INFO");
    let mut tagged = b"ID3\x02\0\0\0\0\x01\x02".to_vec();
    tagged.extend([0; 130]);
    tagged.extend(riff(0x55, &mp3, 0));
    for (file, extension) in [(followed, "wav"), (tagged, "mp3")] {
        let mut decoder = open(file, extension);
        assert_eq!(decoder.format().bits, None);
        assert_eq!(decoder.total_frames(), total);
        assert!(rest(&mut decoder) == whole);
        assert_eq!(decoder.seek(50_000).unwrap(), 50_000);
        assert_eq!(rest(&mut decoder).len(), whole.len() - 100_000);
    }
}

/// These hold the header of the WAV file they were made from. Believing it
/// would play the compressed data as samples: noise at full scale.
#[test]
fn a_wav_header_in_the_middle_of_another_format_is_not_believed() {
    let noise: Vec<u8> = (0..200_000u32)
        .map(|n| (n.wrapping_mul(n) >> 5) as u8)
        .collect();
    let wav = riff(1, &noise, noise.len() as u32);
    let refused = |start: &[u8], extension: &str| {
        let file = [start, &[0; 26], &wav[..]].concat();
        match Decoder::open(source(file), Some(extension)) {
            Err(DecodeError::Unsupported(what)) => what,
            Err(error) => panic!("{error}"),
            Ok(_) => panic!("{extension} was played"),
        }
    };
    assert_eq!(refused(b"wvpk\x06\x29\0\0", "wv"), "WavPack");
    assert_eq!(refused(b"MAC \x96\x0f\0\0", "ape"), "Monkey's Audio");
    refused(b"a format nobody has heard of", "xyz");
    refused(b"a format nobody has heard of", "wav");
    // Where it belongs, also behind a tag, it is.
    assert_eq!(open(wav.clone(), "wav").format().bits, Some(16));
    let tagged = [&b"ID3\x03\0\0\0\0\0\x05hello"[..], &wav].concat();
    assert_eq!(open(tagged, "wav").format().bits, Some(16));
}

/// Buffers are sized by the rate and by how long a packet says it is.
#[test]
fn a_damaged_header_cannot_ask_for_gigabytes() {
    let mut fast = files::wav(&common::full_scale(1_000, 16, 1), 44_100, 16);
    fast[24..28].copy_from_slice(&80_000_000u32.to_le_bytes());
    let opened = Decoder::open(source(fast), Some("wav"));
    assert!(matches!(opened, Err(DecodeError::Unsupported(_))));

    let mut long = fixture("a.alac.m4a");
    let times = long.windows(4).position(|w| w == b"stts").unwrap();
    // The first run's packets last this long.
    long[times + 16..times + 20].copy_from_slice(&0x7fff_ffffu32.to_be_bytes());
    let data = long.windows(4).position(|w| w == b"mdat").unwrap();
    // A pair of channels whose reserved bits aren't zero: undecodable.
    long[data + 4..data + 8].copy_from_slice(&[0x20, 0xff, 0xff, 0xff]);
    let mut decoder = Decoder::open(source(long), Some("m4a")).unwrap();
    let mut out = Vec::new();
    assert!(decoder.next(&mut out).unwrap() > 0);
    assert!(out.capacity() < 1 << 20, "{}", out.capacity());
}

#[test]
fn a_copy_protected_file_says_so() {
    let mut file = fixture("a.aac.m4a");
    let codec = file.windows(4).position(|w| w == b"mp4a").unwrap();
    file[codec..codec + 4].copy_from_slice(b"drms");
    match Decoder::open(source(file), Some("m4b")) {
        Err(DecodeError::Unsupported(what)) => assert_eq!(what, "copy-protected"),
        _ => panic!("it was opened"),
    }
}

#[test]
fn a_file_that_is_no_audio_or_cut_short_is_an_error() {
    let text = Decoder::open(source(b"<html>not found</html>".repeat(50)), Some("flac"));
    assert!(matches!(text, Err(DecodeError::Unsupported(_))));

    let mut short = fixture("deep.alac.m4a");
    // ffmpeg puts the index at the end, so cutting the file would lose it;
    // point past the data instead by removing bytes from the middle.
    short.drain(20_000..36_000);
    let opened = Decoder::open(source(short), Some("m4a"));
    let failed = opened.and_then(|mut d| {
        while d.next(&mut Vec::new())? > 0 {}
        Ok(())
    });
    assert!(failed.is_err());
}

/// Damage may cost the packets it is in, and nothing else may move.
#[test]
fn damage_is_replaced_by_silence_of_the_same_length() {
    let samples = full_scale(40_000, 16, 1);
    let bytes = files::flac(&samples, 44_100, 16);
    let clean = rest(&mut open(bytes.clone(), "flac"));
    // In the first block of 4096 frames, and in one from the middle.
    for (at, block) in [(1_000, 0), (bytes.len() / 2, 4)] {
        let mut bytes = bytes.clone();
        bytes[at] ^= 0x55;
        let mut expected = clean.clone();
        expected[2 * 4096 * block..][..2 * 4096].fill(0.0);
        assert!(rest(&mut open(bytes, "flac")) == expected, "block {block}");
    }

    for name in ["long.aac.m4a", "b.alac.m4a"] {
        let (bytes, clean) = (fixture(name), decode(name));
        for at in (bytes.len() / 4..bytes.len() / 2).step_by(97) {
            let mut bytes = bytes.clone();
            bytes[at..at + 6].iter_mut().for_each(|b| *b ^= 0x5A);
            let got = rest(&mut open(bytes, "m4a"));
            assert_eq!(got.len(), clean.len(), "{name}, byte {at}");
            let last = clean.len() * 3 / 4;
            assert!(got[last..] == clean[last..], "{name}, byte {at}");
        }
    }
}
