//! Symphonia and libopus behind one interface, with encoder delay and padding
//! trimmed so that every codec joins cleanly.

mod head;
mod mp4;
mod sbr;

use std::collections::VecDeque;
use std::io::{ErrorKind, Seek, SeekFrom};
use std::ops::RangeInclusive;
use std::sync::LazyLock;

use lyre_signal::SourceFormat;
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_ALAC, CODEC_ID_FLAC, CODEC_ID_MP3, CODEC_ID_OPUS, CODEC_ID_PCM_ALAW,
    CODEC_ID_PCM_F32BE, CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F64BE, CODEC_ID_PCM_F64LE,
    CODEC_ID_PCM_MULAW, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{
    AudioCodecId, AudioCodecParameters, AudioDecoder, AudioDecoderOptions,
};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::{FORMAT_ID_AIFF, FORMAT_ID_FLAC, FORMAT_ID_WAVE};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{TimeBase, Timestamp};

use crate::MediaSource;

#[derive(Debug, Clone, thiserror::Error)]
pub enum DecodeError {
    #[error("this file's format is not supported: {0}")]
    Unsupported(String),
    #[error("reading the track failed: {0}")]
    Io(String),
    #[error("the file is damaged: {0}")]
    Corrupt(String),
}

impl From<Error> for DecodeError {
    fn from(error: Error) -> Self {
        match error {
            Error::IoError(e) => e.into(),
            Error::Unsupported(what) => Self::Unsupported(what.into()),
            Error::ResetRequired => Self::Unsupported("several streams joined in one file".into()),
            other => Self::Corrupt(other.to_string()),
        }
    }
}

impl From<std::io::Error> for DecodeError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::UnexpectedEof => Self::Corrupt("it ends too early".into()),
            _ => Self::Io(error.to_string()),
        }
    }
}

static CODECS: LazyLock<CodecRegistry> = LazyLock::new(|| {
    let mut codecs = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut codecs);
    #[cfg(feature = "opus")]
    codecs.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
    codecs
});

/// Undecodable packets in a row before the file counts as damaged. Fewer are
/// replaced by silence of the same length.
const MAX_BAD_PACKETS: u32 = 24;

/// Anything else is a damaged header, and buffers are sized by it.
const RATES: RangeInclusive<u32> = 1_000..=768_000;

/// In frames, from FLAC. A damaged packet may claim to last for hours.
const LONGEST_PACKET: i64 = 65_535;

/// How many of the first packets are searched for a hidden HE-AAC extension.
const SBR_PROBE: usize = 8;

pub struct Decoder {
    /// Only absent while the file is being opened again.
    reader: Option<Box<dyn FormatReader>>,
    codec: Box<dyn AudioDecoder>,
    hint: Hint,
    track: u32,
    ticks: TimeBase,
    format: SourceFormat,
    codec_id: AudioCodecId,
    fold: Fold,
    /// Linear, from the Opus header.
    gain: f64,
    /// The container's frame number of the first frame to play.
    start: i64,
    /// One past the last frame to play.
    end: Option<i64>,
    estimate: Option<u64>,
    /// The first timestamp in the file; negative when the container counts the
    /// encoder's delay as time before zero.
    origin: i64,
    /// The container frame the next decoded block should start at.
    cursor: i64,
    /// Frames before this one are decoded and dropped.
    from: i64,
    bad_packets: u32,
    /// Packets read ahead of their turn.
    ahead: VecDeque<Packet>,
    /// Finished samples that a seek had to decode to know where it landed.
    pending: Vec<f64>,
    scratch: Vec<f64>,
}

impl Decoder {
    /// `extension` is a hint, such as "flac".
    pub fn open(
        mut source: Box<dyn MediaSource>,
        extension: Option<&str>,
    ) -> Result<Self, DecodeError> {
        let mut hint = Hint::new();
        if let Some(extension) = extension {
            hint.with_extension(extension);
        }
        let mut head = head::Head::default();
        let mut edits = Vec::new();
        if source.is_seekable() {
            head = head::read_head(&mut *source)?;
            if let Some(mp3) = head.mp3.take() {
                source = Box::new(head::Part::new(source, mp3)?);
                hint = Hint::new();
                hint.with_extension("mp3");
            }
            edits = mp4::read_edits(&mut *source)?;
            source.seek(SeekFrom::Start(0))?;
        }
        if edits.iter().any(|edit| edit.is_locked) {
            return Err(DecodeError::Unsupported("copy-protected".into()));
        }
        let reader = probe(MediaSourceStream::new(source, STREAM), &hint)?;
        // Raw samples have nothing to check them by. Whatever comes after a
        // header in the middle of a file may be anything.
        let format = reader.format_info().format;
        if matches!(format, FORMAT_ID_WAVE | FORMAT_ID_AIFF) && !head.is_raw {
            return Err(DecodeError::Unsupported("unknown format".into()));
        }

        let track = reader
            .default_track(TrackType::Audio)
            .ok_or_else(|| DecodeError::Unsupported("no audio in it".into()))?
            .clone();
        let Some(CodecParameters::Audio(mut params)) = track.codec_params.clone() else {
            return Err(DecodeError::Unsupported("unknown codec".into()));
        };
        let codec_id = params.codec;
        let gain = if codec_id == CODEC_ID_OPUS {
            let gain = opus_gain(params.extra_data.as_deref());
            // Without its header the adapter leaves the pre-skip to us; its
            // own version forgets the part that reaches into a second packet.
            params.extra_data = None;
            gain
        } else {
            1.0
        };

        let codec = make_codec(&params)?;
        let known = codec.codec_params();
        let sample_rate = known
            .sample_rate
            .or(params.sample_rate)
            .filter(|rate| RATES.contains(rate))
            .ok_or_else(|| DecodeError::Unsupported("no sensible sample rate".into()))?;
        let channels = known.channels.clone().or(params.channels.clone());
        let fold = Fold::new(channels.as_ref());
        // Folding channels together leaves nothing that fits a whole number of
        // bits, so such a file is never called exact.
        let bits = (!matches!(fold, Fold::Mix(_)))
            .then(|| depth(&params, known))
            .flatten();

        let ticks = track
            .time_base
            .or_else(|| TimeBase::try_from_recip(sample_rate))
            .unwrap_or_default();
        let edit = edits.iter().find(|e| e.track == track.id);
        let (start, end, estimate) = bounds(&track, codec_id, edit, |ticks_count| {
            to_frames(ticks_count, ticks, sample_rate)
        });

        let mut decoder = Self {
            reader: Some(reader),
            codec,
            hint,
            track: track.id,
            ticks,
            format: SourceFormat { sample_rate, bits },
            codec_id,
            fold,
            gain,
            start,
            end,
            estimate,
            origin: 0,
            cursor: 0,
            from: start,
            bad_packets: 0,
            ahead: VecDeque::new(),
            pending: Vec::new(),
            scratch: Vec::new(),
        };
        if codec_id == CODEC_ID_AAC {
            decoder.refuse_hidden_sbr(&params)?;
        }
        if let Some(first) = decoder.peek()? {
            decoder.origin = first;
            // The first packet may be too damaged to be found.
            decoder.cursor = first.min(start);
        }
        Ok(decoder)
    }

    pub fn format(&self) -> SourceFormat {
        self.format
    }

    /// Frames after trimming, when the file says.
    pub fn total_frames(&self) -> Option<u64> {
        self.end.map(|end| (end - self.start).max(0) as u64)
    }

    /// The length worked out from the file's size, for files that don't say.
    pub fn estimated_frames(&self) -> Option<u64> {
        self.total_frames().or(self.estimate)
    }

    /// Appends interleaved stereo samples and returns the frames added; 0 at
    /// the end. Integer samples scale by 2^(bits-1), so they convert back
    /// exactly. Mono is doubled; more than two channels are folded down.
    pub fn next(&mut self, out: &mut Vec<f64>) -> Result<usize, DecodeError> {
        if !self.pending.is_empty() {
            let frames = self.pending.len() / 2;
            out.append(&mut self.pending);
            return Ok(frames);
        }
        self.decode_some(out)
    }

    /// Lands on exactly `frame`, or at the end, and returns where it landed.
    pub fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
        let frame = self.total_frames().map_or(frame, |total| frame.min(total));
        let goal = self.start + frame.min(i64::MAX as u64 / 4) as i64;
        self.pending.clear();
        self.bad_packets = 0;
        self.from = goal;
        if self.end.is_some_and(|end| goal >= end) {
            self.cursor = goal;
            self.ahead.clear();
            return Ok(frame);
        }

        let warm_up = self.warm_up();
        let mut back = warm_up;
        loop {
            let target = (goal - back).max(self.origin);
            let landed = self.land(target)?;
            // Containers may land late, near the end most of all.
            if landed.is_some_and(|at| at <= (goal - warm_up).max(self.origin)) {
                break;
            }
            if target == self.origin {
                self.open_again()?;
                break;
            }
            back = 2 * back + i64::from(self.format.sample_rate) / 2;
        }
        self.codec.reset();
        self.cursor = self.peek()?.unwrap_or(self.origin).min(goal);

        let mut found = Vec::new();
        let frames = self.decode_some(&mut found)?;
        self.pending = found;
        let landed = if frames > 0 { goal } else { self.cursor };
        Ok((landed.min(goal) - self.start).max(0) as u64)
    }

    fn decode_some(&mut self, out: &mut Vec<f64>) -> Result<usize, DecodeError> {
        loop {
            if self.end.is_some_and(|end| self.cursor >= end) {
                return Ok(0);
            }
            let Some(packet) = self.read()? else {
                return Ok(0);
            };
            let at = self.frame_of(packet.pts);
            let gap = at - self.cursor;
            // Symphonia drops a FLAC frame it can't parse. Silence keeps
            // everything after it in its place.
            if gap > self.jitter() && gap < i64::from(self.format.sample_rate) * 10 {
                self.scratch.clear();
                self.scratch.resize(gap as usize * self.fold.width(), 0.0);
                let kept = self.keep(out);
                self.ahead.push_front(packet);
                if kept > 0 {
                    return Ok(kept);
                }
                continue;
            }
            match self.codec.decode(&packet) {
                Ok(decoded) => {
                    if decoded.num_planes() != self.fold.width() {
                        self.fold = Fold::new(Some(decoded.spec().channels()));
                    }
                    decoded.copy_to_vec_interleaved(&mut self.scratch);
                    self.bad_packets = 0;
                }
                Err(Error::ResetRequired) => return Err(Error::ResetRequired.into()),
                Err(error) => {
                    let first = self.cursor == self.origin;
                    self.bad_packets += 1;
                    if self.bad_packets > MAX_BAD_PACKETS
                        || first && matches!(error, Error::Unsupported(_))
                    {
                        return Err(match error {
                            // The packet is in memory: it is too short, and
                            // nothing is wrong with the source.
                            Error::IoError(e) => DecodeError::Corrupt(e.to_string()),
                            error => error.into(),
                        });
                    }
                    let frames = self.to_frames(packet.block_dur().get() as i64);
                    let frames = frames.clamp(0, LONGEST_PACKET);
                    self.scratch.clear();
                    self.scratch
                        .resize(frames as usize * self.fold.width(), 0.0);
                }
            }
            let kept = self.keep(out);
            if kept > 0 {
                return Ok(kept);
            }
        }
    }

    /// Moves the part of `scratch` that should be heard to `out`.
    fn keep(&mut self, out: &mut Vec<f64>) -> usize {
        let width = self.fold.width();
        let frames = (self.scratch.len() / width) as i64;
        let (first, last) = (self.cursor, self.cursor + frames);
        self.cursor = last;
        let from = self.from.clamp(first, last);
        let to = self.end.unwrap_or(last).clamp(from, last);
        let samples = (from - first) as usize * width..(to - first) as usize * width;
        self.fold.append(&self.scratch[samples], self.gain, out);
        (to - from) as usize
    }

    fn read(&mut self) -> Result<Option<Packet>, DecodeError> {
        if let Some(packet) = self.ahead.pop_front() {
            return Ok(Some(packet));
        }
        let Some(reader) = &mut self.reader else {
            return Ok(None);
        };
        loop {
            match reader.next_packet()? {
                Some(packet) if packet.track_id != self.track => {}
                packet => return Ok(packet),
            }
        }
    }

    /// The first frame of the next packet.
    fn peek(&mut self) -> Result<Option<i64>, DecodeError> {
        if let Some(packet) = self.read()? {
            self.ahead.push_front(packet);
        }
        Ok(self.ahead.front().map(|packet| self.frame_of(packet.pts)))
    }

    /// Moves the container to a packet near `target` and returns where that
    /// packet starts, or None if the container couldn't.
    fn land(&mut self, target: i64) -> Result<Option<i64>, DecodeError> {
        self.ahead.clear();
        // Symphonia's FLAC parser can keep the frame number from before a seek
        // back, and then takes no earlier frame for real.
        if target < self.cursor && self.is_flac_file() {
            self.open_again()?;
        }
        let ts = Timestamp::new(self.to_ticks(target));
        let track_id = self.track;
        let Some(reader) = &mut self.reader else {
            return Ok(None);
        };
        match reader.seek(SeekMode::Accurate, SeekTo::Timestamp { ts, track_id }) {
            Ok(_) => {}
            Err(Error::IoError(e)) if e.kind() != ErrorKind::UnexpectedEof => return Err(e.into()),
            Err(_) => return Ok(None),
        }
        match self.peek() {
            Err(DecodeError::Io(e)) => Err(DecodeError::Io(e)),
            landed => Ok(landed.unwrap_or_default()),
        }
    }

    fn is_flac_file(&self) -> bool {
        let format = self.reader.as_ref().map(|r| r.format_info().format);
        format == Some(FORMAT_ID_FLAC)
    }

    fn open_again(&mut self) -> Result<(), DecodeError> {
        self.ahead.clear();
        if let Some(reader) = self.reader.take() {
            let mut stream = reader.into_inner();
            stream.seek(SeekFrom::Start(0))?;
            self.reader = Some(probe(stream, &self.hint)?);
        }
        Ok(())
    }

    fn refuse_hidden_sbr(&mut self, params: &AudioCodecParameters) -> Result<(), DecodeError> {
        let mut packets = VecDeque::new();
        while packets.len() < SBR_PROBE {
            match self.read()? {
                Some(packet) => packets.push_back(packet),
                None => break,
            }
        }
        let mut marked = 0;
        for packet in &packets {
            if sbr::is_in(&packet.data, |cut| {
                make_codec(params)
                    .is_ok_and(|mut codec| codec.decode(&whole_packet(packet, cut)).is_ok())
            }) {
                marked += 1;
            }
        }
        let count = packets.len();
        self.ahead = packets;
        if marked > 0 && 2 * marked >= count {
            return Err(DecodeError::Unsupported("HE-AAC".into()));
        }
        Ok(())
    }

    /// Frames to decode ahead of a seek's goal, so that what the codec carries
    /// from one packet to the next has settled by then.
    fn warm_up(&self) -> i64 {
        match self.codec_id {
            // The bit reservoir can reach back nine frames.
            CODEC_ID_MP3 => 10 * 1152,
            CODEC_ID_AAC => 3 * 1024,
            // RFC 7845 asks for at least 80 ms.
            CODEC_ID_OPUS => 9600,
            CODEC_ID_VORBIS => 2 * 8192,
            _ => 0,
        }
    }

    fn frame_of(&self, ts: Timestamp) -> i64 {
        self.to_frames(ts.get())
    }

    fn to_frames(&self, ticks: i64) -> i64 {
        to_frames(ticks, self.ticks, self.format.sample_rate)
    }

    fn to_ticks(&self, frame: i64) -> i64 {
        let ticks = i128::from(frame) * i128::from(self.ticks.denom.get())
            / (i128::from(self.ticks.numer.get()) * i128::from(self.format.sample_rate));
        ticks as i64
    }

    /// How far a timestamp may be off without meaning that audio is missing.
    fn jitter(&self) -> i64 {
        let exact =
            self.ticks.numer.get() == 1 && self.ticks.denom.get() == self.format.sample_rate;
        if exact { 0 } else { 64 }
    }
}

const STREAM: MediaSourceStreamOptions = MediaSourceStreamOptions {
    buffer_len: 128 * 1024,
};

fn probe(
    stream: MediaSourceStream<'static>,
    hint: &Hint,
) -> Result<Box<dyn FormatReader>, DecodeError> {
    let (format, meta) = (FormatOptions::default(), MetadataOptions::default());
    Ok(symphonia::default::get_probe().probe(hint, stream, format, meta)?)
}

fn make_codec(params: &AudioCodecParameters) -> Result<Box<dyn AudioDecoder>, DecodeError> {
    // Trimming is done here, for every codec alike.
    let options = AudioDecoderOptions::default().gapless(false);
    CODECS
        .make_audio_decoder(params, &options)
        .map_err(|error| match error {
            Error::Unsupported("aac: aac too complex") => {
                DecodeError::Unsupported("AAC other than plain stereo LC".into())
            }
            error => error.into(),
        })
}

fn whole_packet(like: &Packet, data: Vec<u8>) -> Packet {
    Packet::new(like.track_id, like.pts, like.dur, data)
}

fn to_frames(ticks: i64, base: TimeBase, rate: u32) -> i64 {
    let scaled = i128::from(ticks) * i128::from(base.numer.get()) * i128::from(rate);
    let denom = i128::from(base.denom.get());
    ((scaled + denom / 2).div_euclid(denom)) as i64
}

/// First frame, end and estimated length, all but the last in the container's
/// own count.
fn bounds(
    track: &Track,
    codec: AudioCodecId,
    edit: Option<&mp4::Edit>,
    frames: impl Fn(i64) -> i64,
) -> (i64, Option<i64>, Option<u64>) {
    let counted = track.num_frames.map(|n| n as i64);
    if let Some(edit) = edit {
        let coded = track.duration.map(|d| frames(d.get() as i64));
        let (start, end) = edit.bounds(coded, &frames);
        return (start, end, None);
    }
    match codec {
        // Without a LAME tag the count is only a guess from the bit rate, and
        // cutting there could lose the end of the track.
        CODEC_ID_MP3 if track.delay.is_none() => (0, None, track.num_frames),
        // Symphonia estimates an ADTS file's length too.
        CODEC_ID_AAC => (0, None, track.num_frames),
        CODEC_ID_OPUS | CODEC_ID_VORBIS => {
            let skipped = track.start_ts.get() + i64::from(track.delay.unwrap_or(0));
            (skipped.max(0), counted, None)
        }
        _ => (0, counted, None),
    }
}

fn depth(asked: &AudioCodecParameters, known: &AudioCodecParameters) -> Option<u8> {
    let bits = || known.bits_per_sample.or(asked.bits_per_sample);
    let bits = match asked.codec {
        CODEC_ID_FLAC => bits(),
        // The demuxer leaves this out; it is in ALAC's own header.
        CODEC_ID_ALAC => bits().or(asked.extra_data.as_ref()?.get(5).map(|b| u32::from(*b))),
        CODEC_ID_PCM_F32LE | CODEC_ID_PCM_F32BE | CODEC_ID_PCM_F64LE | CODEC_ID_PCM_F64BE
        | CODEC_ID_PCM_ALAW | CODEC_ID_PCM_MULAW => None,
        CODEC_ID_AAC | CODEC_ID_MP3 | CODEC_ID_OPUS | CODEC_ID_VORBIS => None,
        _ => bits(),
    };
    bits.and_then(|bits| u8::try_from(bits).ok())
}

/// The output gain in an Opus header, which players are asked to apply.
fn opus_gain(header: Option<&[u8]>) -> f64 {
    let Some([version, _, _, _, _, _, _, _, low, high, ..]) = header.and_then(|h| h.get(8..))
    else {
        return 1.0;
    };
    // MP4 stores the same header big-endian and as version 0.
    let steps = match version {
        0 => i16::from_be_bytes([*low, *high]),
        _ => i16::from_le_bytes([*low, *high]),
    };
    match steps {
        0 => 1.0,
        steps => 10f64.powf(f64::from(steps) / 256.0 / 20.0),
    }
}

/// How the file's channels become two.
enum Fold {
    Mono,
    Stereo,
    /// Left and right weights per channel.
    Mix(Vec<[f64; 2]>),
}

impl Fold {
    fn new(channels: Option<&Channels>) -> Self {
        let Some(channels) = channels else {
            return Self::Stereo;
        };
        match (channels.count(), channels) {
            (0 | 1, _) => Self::Mono,
            (2, _) => Self::Stereo,
            (_, Channels::Positioned(set)) => Self::mix(set.iter().map(weights).collect()),
            (count, _) => {
                let mut table = vec![[0.0; 2]; count];
                table[0] = [1.0, 0.0];
                table[1] = [0.0, 1.0];
                Self::Mix(table)
            }
        }
    }

    /// Scales the weights down so that no input can clip.
    fn mix(mut table: Vec<[f64; 2]>) -> Self {
        let loudest = (0..2)
            .map(|side| table.iter().map(|w| w[side]).sum::<f64>())
            .fold(1.0, f64::max);
        for weight in table.iter_mut().flatten() {
            *weight /= loudest;
        }
        Self::Mix(table)
    }

    fn width(&self) -> usize {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Mix(table) => table.len(),
        }
    }

    fn append(&self, samples: &[f64], gain: f64, out: &mut Vec<f64>) {
        let from = out.len();
        match self {
            Self::Mono => out.extend(samples.iter().flat_map(|s| [*s, *s])),
            Self::Stereo => out.extend_from_slice(samples),
            Self::Mix(table) => {
                for frame in samples.chunks_exact(table.len()) {
                    for side in 0..2 {
                        out.push(frame.iter().zip(table).map(|(s, w)| s * w[side]).sum());
                    }
                }
            }
        }
        if gain != 1.0 {
            out[from..].iter_mut().for_each(|s| *s *= gain);
        }
    }
}

/// The usual fold-down: centre and surrounds 3 dB lower, no low-frequency
/// channel.
fn weights(position: Position) -> [f64; 2] {
    const HALF_POWER: f64 = std::f64::consts::FRAC_1_SQRT_2;
    const LEFT: Position = Position::REAR_LEFT
        .union(Position::SIDE_LEFT)
        .union(Position::TOP_FRONT_LEFT)
        .union(Position::TOP_REAR_LEFT)
        .union(Position::TOP_SIDE_LEFT);
    const RIGHT: Position = Position::REAR_RIGHT
        .union(Position::SIDE_RIGHT)
        .union(Position::TOP_FRONT_RIGHT)
        .union(Position::TOP_REAR_RIGHT)
        .union(Position::TOP_SIDE_RIGHT);
    const FRONT_LEFT: Position = Position::FRONT_LEFT
        .union(Position::FRONT_LEFT_CENTER)
        .union(Position::FRONT_LEFT_WIDE);
    const FRONT_RIGHT: Position = Position::FRONT_RIGHT
        .union(Position::FRONT_RIGHT_CENTER)
        .union(Position::FRONT_RIGHT_WIDE);
    const LOW: Position = Position::LFE1.union(Position::LFE2);
    const CENTER: Position = Position::FRONT_CENTER;
    if FRONT_LEFT.contains(position) {
        [1.0, 0.0]
    } else if FRONT_RIGHT.contains(position) {
        [0.0, 1.0]
    } else if LEFT.contains(position) {
        [HALF_POWER, 0.0]
    } else if RIGHT.contains(position) {
        [0.0, HALF_POWER]
    } else if LOW.contains(position) {
        [0.0, 0.0]
    } else if CENTER.contains(position) {
        [HALF_POWER; 2]
    } else {
        [0.5; 2]
    }
}
