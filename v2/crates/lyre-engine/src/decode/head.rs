//! What a file's first bytes say it is.
//!
//! Symphonia searches on until something looks like a format it knows. A
//! WavPack or Monkey's Audio file holds the header of the WAV file it was made
//! from, so its compressed data would be played as raw samples: noise at full
//! scale.

use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

use super::DecodeError;
use crate::MediaSource;

const FOREIGN: [(&[u8], &str); 12] = [
    (b"wvpk", "WavPack"),
    (b"MAC ", "Monkey's Audio"),
    (b"MACF", "Monkey's Audio"),
    (b"\x30\x26\xb2\x75\x8e\x66\xcf\x11", "Windows Media"),
    (b"TTA", "True Audio"),
    (b"OFR ", "OptimFROG"),
    (b"ajkg", "Shorten"),
    (b"tBaK", "TAK"),
    (b"MP+", "Musepack"),
    (b"MPCK", "Musepack"),
    (b"DSD ", "DSD"),
    (b"FRM8", "DSD"),
];

#[derive(Debug, Default, PartialEq)]
pub(super) struct Head {
    /// Whether raw samples may follow, because the file starts as such a file
    /// does.
    pub is_raw: bool,
    /// Where the MP3 is, in a WAV file that only wraps one.
    pub mp3: Option<Range<u64>>,
}

pub(super) fn read_head(source: &mut dyn MediaSource) -> Result<Head, DecodeError> {
    let start = after_tags(source)?;
    let mut magic = [0; 12];
    source.seek(SeekFrom::Start(start))?;
    if !fill(source, &mut magic)? {
        return Ok(Head::default());
    }
    if let Some((_, name)) = FOREIGN.iter().find(|(m, _)| magic.starts_with(m)) {
        return Err(DecodeError::Unsupported((*name).into()));
    }
    let is_wave = magic.starts_with(b"RIFF") && magic.ends_with(b"WAVE");
    Ok(Head {
        is_raw: is_wave || magic.starts_with(b"FORM"),
        mp3: if is_wave {
            mp3_inside(source, start + 12)?
        } else {
            None
        },
    })
}

/// Tag editors put ID3 in front of anything, now and then twice.
fn after_tags(source: &mut dyn MediaSource) -> io::Result<u64> {
    let mut at = 0;
    for _ in 0..4 {
        let mut tag = [0; 10];
        source.seek(SeekFrom::Start(at))?;
        if !fill(source, &mut tag)? || !tag.starts_with(b"ID3") {
            break;
        }
        let size = tag[6..].iter().fold(0, |n, b| n << 7 | u64::from(b & 0x7f));
        let footer = if tag[5] & 0x10 == 0 { 0 } else { 10 };
        at += 10 + size + footer;
    }
    Ok(at)
}

fn mp3_inside(source: &mut dyn MediaSource, mut at: u64) -> io::Result<Option<Range<u64>>> {
    const MPEG: u16 = 0x50;
    const MP3: u16 = 0x55;
    let end = source.seek(SeekFrom::End(0))?;
    let mut is_mp3 = false;
    // A sound file has a handful of chunks before its samples.
    for _ in 0..64 {
        let mut head = [0; 10];
        source.seek(SeekFrom::Start(at))?;
        if !fill(source, &mut head)? {
            return Ok(None);
        }
        let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        let body = at + 8;
        match &head[..4] {
            b"fmt " => {
                is_mp3 = matches!(u16::from_le_bytes([head[8], head[9]]), MPEG | MP3);
                if !is_mp3 {
                    return Ok(None);
                }
            }
            // A program that couldn't go back to fill in the size left 0.
            b"data" if size == 0 => return Ok(is_mp3.then_some(body..end)),
            b"data" => return Ok(is_mp3.then(|| body..(body + size).min(end))),
            _ => {}
        }
        at = body + size + size % 2;
    }
    Ok(None)
}

/// False at the end of the file.
fn fill(source: &mut dyn MediaSource, buffer: &mut [u8]) -> io::Result<bool> {
    match source.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// One part of a file, as if it were the whole.
pub(super) struct Part {
    source: Box<dyn MediaSource>,
    range: Range<u64>,
    at: u64,
}

impl Part {
    pub fn new(mut source: Box<dyn MediaSource>, range: Range<u64>) -> io::Result<Self> {
        source.seek(SeekFrom::Start(range.start))?;
        Ok(Self {
            at: range.start,
            source,
            range,
        })
    }
}

impl Read for Part {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.range.end.saturating_sub(self.at);
        let wanted = buffer
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = self.source.read(&mut buffer[..wanted])?;
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Part {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let goal = match to {
            SeekFrom::Start(n) => self.range.start.checked_add(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
            SeekFrom::End(n) => self.range.end.checked_add_signed(n),
        };
        let goal = goal
            .filter(|goal| *goal >= self.range.start)
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.at = self.source.seek(SeekFrom::Start(goal))?;
        Ok(self.at - self.range.start)
    }
}

impl MediaSource for Part {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.range.end - self.range.start)
    }
}
