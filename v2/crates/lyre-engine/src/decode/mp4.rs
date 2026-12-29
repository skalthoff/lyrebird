//! Encoder delay and padding from an MP4 file. Symphonia parses the edit list
//! but neither applies nor exposes it.

use std::io::{self, BufReader, Read, Seek, SeekFrom};

/// What one audio track says about the part of it to play.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Edit {
    pub track: u32,
    /// Only the shop that sold it can open it.
    pub is_locked: bool,
    /// Where playback starts, in the track's own ticks.
    from: i64,
    /// How long it lasts and in how many ticks per second.
    length: Option<(u64, u32)>,
    ticks_per_second: u32,
    /// Apple's own count in frames: delay and length.
    gapless: Option<(u64, u64)>,
}

impl Edit {
    /// First frame and end, given the frames there are and a way to turn the
    /// track's ticks into frames.
    pub fn bounds(&self, coded: Option<i64>, frames: impl Fn(i64) -> i64) -> (i64, Option<i64>) {
        if let Some((delay, length)) = self.gapless {
            return (delay as i64, Some((delay + length) as i64));
        }
        let start = frames(self.from);
        // A file in fragments has none in its header.
        let coded = coded.filter(|frames| *frames > 0);
        let Some((length, per_second)) = self.length.filter(|(length, _)| *length > 0) else {
            return (start, coded);
        };
        let ticks = i128::from(length) * i128::from(self.ticks_per_second);
        let end = start + frames((ticks / i128::from(per_second)) as i64);
        // Movies often count in milliseconds. When the edit reaches the end of
        // what was coded, as near as it can tell, the coded length is exact.
        let slack = frames(i64::from(self.ticks_per_second.div_ceil(per_second))) + 1;
        match coded {
            Some(coded) if (coded - end).abs() <= slack || end > coded => (start, Some(coded)),
            _ => (start, Some(end)),
        }
    }
}

const MAX_DEPTH: u32 = 8;

/// Reads the edits of every audio track. Anything that isn't an MP4 file, or
/// makes no sense, has none.
pub(super) fn read_edits<S: Read + Seek + ?Sized>(source: &mut S) -> io::Result<Vec<Edit>> {
    let mut file = BufReader::with_capacity(4096, source);
    let end = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    let mut head = [0; 8];
    if end < 8 || !fill(&mut file, &mut head)? || &head[4..] != b"ftyp" {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(0))?;
    let mut movie = Movie::default();
    walk(&mut file, end, 0, &mut movie)?;
    let Movie {
        ticks_per_second,
        mut tracks,
        length,
        gapless,
    } = movie;
    tracks.retain(|t| t.is_audio && t.edit.ticks_per_second > 0);
    let only_one = tracks.len() == 1;
    Ok(tracks
        .into_iter()
        .map(|t| Edit {
            length: t
                .length
                .filter(|length| *length > 0)
                .or(length)
                .zip(Some(ticks_per_second).filter(|per_second| *per_second > 0)),
            gapless: gapless.filter(|_| only_one),
            ..t.edit
        })
        .collect())
}

#[derive(Default)]
struct Movie {
    ticks_per_second: u32,
    tracks: Vec<TrackBox>,
    /// Of a file in fragments, in the movie's ticks.
    length: Option<u64>,
    gapless: Option<(u64, u64)>,
}

#[derive(Default)]
struct TrackBox {
    edit: Edit,
    length: Option<u64>,
    is_audio: bool,
}

/// Goes through the boxes up to `end`, and into the ones that matter.
fn walk<S: Read + Seek>(file: &mut S, end: u64, depth: u32, movie: &mut Movie) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let mut at = file.stream_position()?;
    while at + 8 <= end {
        let mut head = [0; 8];
        if !fill(file, &mut head)? {
            return Ok(());
        }
        let mut size = u64::from(u32_at(&head, 0));
        let mut header = 8;
        if size == 1 {
            let mut wide = [0; 8];
            if !fill(file, &mut wide)? {
                return Ok(());
            }
            size = u64::from_be_bytes(wide);
            header = 16;
        } else if size == 0 {
            size = end - at;
        }
        let Some(next) = at.checked_add(size).filter(|n| size >= header && *n <= end) else {
            return Ok(());
        };
        let body = size - header;
        match &head[4..] {
            b"trak" => {
                movie.tracks.push(TrackBox::default());
                walk(file, next, depth + 1, movie)?;
            }
            b"moov" | b"mvex" | b"edts" | b"mdia" | b"minf" | b"stbl" | b"udta" | b"ilst" => {
                walk(file, next, depth + 1, movie)?;
            }
            b"meta" => {
                skip(file, 4)?;
                walk(file, next, depth + 1, movie)?;
            }
            b"mvhd" | b"mehd" | b"mdhd" | b"tkhd" | b"stsd" | b"hdlr" | b"elst" | b"----" => {
                let mut data = vec![0; body.min(64 * 1024) as usize];
                if !fill(file, &mut data)? {
                    return Ok(());
                }
                movie.take(&head[4..], &data);
            }
            _ => {}
        }
        at = next;
        file.seek(SeekFrom::Start(at))?;
    }
    Ok(())
}

impl Movie {
    fn take(&mut self, kind: &[u8], data: &[u8]) {
        let wide = data.first() == Some(&1);
        // Creation and modification times come first, 4 or 8 bytes each.
        let after_times = if wide { 20 } else { 12 };
        match kind {
            b"mvhd" => self.ticks_per_second = read_u32(data, after_times).unwrap_or(0),
            b"mehd" => {
                let short = || read_u32(data, 4).map(u64::from);
                let long = || Some(u64::from_be_bytes(data.get(4..12)?.try_into().ok()?));
                self.length = if wide { long() } else { short() };
            }
            b"----" => self.gapless = self.gapless.or(itunes_gapless(data)),
            _ => {
                let Some(track) = self.tracks.last_mut() else {
                    return;
                };
                match kind {
                    b"tkhd" => track.edit.track = read_u32(data, after_times).unwrap_or(0),
                    b"mdhd" => {
                        track.edit.ticks_per_second = read_u32(data, after_times).unwrap_or(0);
                    }
                    b"stsd" => {
                        let codec = data.get(12..16).unwrap_or_default();
                        track.edit.is_locked = matches!(codec, b"drms" | b"aavd" | b"enca");
                    }
                    // The tags after the last track have a handler of their own.
                    b"hdlr" => track.is_audio |= data.get(8..12) == Some(b"soun"),
                    _ => track.take_edits(data, wide),
                }
            }
        }
    }
}

impl TrackBox {
    fn take_edits(&mut self, data: &[u8], wide: bool) {
        let count = read_u32(data, 4).unwrap_or(0) as usize;
        let entries = data.get(8..).unwrap_or_default();
        let entries = entries.chunks_exact(if wide { 20 } else { 12 }).take(count);
        let mut parts = entries.filter_map(|e| {
            let (length, from) = if wide {
                let from = u64::from_be_bytes(e.get(8..16)?.try_into().ok()?);
                (
                    u64::from_be_bytes(e.get(..8)?.try_into().ok()?),
                    from as i64,
                )
            } else {
                let from = read_u32(e, 4)? as i32;
                (u64::from(read_u32(e, 0)?), i64::from(from))
            };
            // A start of -1 stands for a pause before the track.
            (from >= 0).then_some((length, from))
        });
        if let Some((length, from)) = parts.next() {
            self.edit.from = from;
            // Several parts can't be played as one stretch; start at the first
            // and play to the end.
            self.length = parts.next().is_none().then_some(length);
        }
    }
}

/// Reads iTunes' `iTunSMPB` comment: delay, padding and length in hex.
fn itunes_gapless(data: &[u8]) -> Option<(u64, u64)> {
    let find = |needle: &[u8]| data.windows(needle.len()).position(|w| w == needle);
    find(b"iTunSMPB")?;
    let text = data.get(find(b"data")? + 12..)?;
    let text = std::str::from_utf8(text).ok()?;
    let mut fields = text.trim_matches(['\0', ' ']).split(' ').skip(1);
    let mut number = || u64::from_str_radix(fields.next()?, 16).ok();
    let (delay, _padding, length) = (number()?, number()?, number()?);
    (length > 0 && delay < 1 << 20 && length < 1 << 48).then_some((delay, length))
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    read_u32(data, at).unwrap_or(0)
}

fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// False when the file ends first.
fn fill<S: Read>(file: &mut S, buffer: &mut [u8]) -> io::Result<bool> {
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

fn skip<S: Seek>(file: &mut S, bytes: i64) -> io::Result<()> {
    file.seek(SeekFrom::Current(bytes)).map(|_| ())
}
