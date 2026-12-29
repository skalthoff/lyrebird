#!/usr/bin/env python3
"""Recreates the encoded files in this folder. Needs ffmpeg.

tests/common/mod.rs holds the same two signals, so tests know every sample.
"""
import math
import pathlib
import subprocess
import tempfile
import wave

HERE = pathlib.Path(__file__).parent


def noise(frames, spread):
    """Smoothed noise from integers only, so any language gives the same."""
    state, level, out = 0x2545F491, [0, 0], []
    for _ in range(frames):
        for side in range(2):
            state ^= (state << 13) & 0xFFFFFFFF
            state ^= state >> 17
            state ^= (state << 5) & 0xFFFFFFFF
            level[side] += (state % (2 * spread + 1) - spread - level[side]) // 2
            out.append(level[side])
    return out


def tones(frames, rate):
    """A low tone on the left, a higher one on the right."""
    out = []
    for n in range(frames):
        for hz in (220.0, 997.0):
            out.append(round(16000 * math.sin(2 * math.pi * hz * n / rate)))
    return out


def encode(name, samples, rate, width, *options):
    with tempfile.NamedTemporaryFile(suffix=".wav") as source:
        with wave.open(source.name, "wb") as f:
            f.setnchannels(2)
            f.setsampwidth(width)
            f.setframerate(rate)
            f.writeframes(b"".join(s.to_bytes(width, "little", signed=True) for s in samples))
        command = ["ffmpeg", "-v", "error", "-y", "-bitexact", "-i", source.name]
        subprocess.run([*command, *options, "-bitexact", HERE / name], check=True)


CUT = 5011
quiet = noise(12000, 300)
halves = {"a": quiet[: 2 * CUT], "b": quiet[2 * CUT :]}
for name, part in halves.items():
    encode(f"{name}.flac", part, 44100, 2)
    encode(f"{name}.alac.m4a", part, 44100, 2, "-c:a", "alac")
deep = noise(9000, 40000)
encode("deep.flac", deep, 96000, 3)
encode("deep.alac.m4a", deep, 96000, 3, "-c:a", "alac")
FRAGMENTS = "-movflags +empty_moov+default_base_moof -frag_duration 20000".split()
encode("deep.fragments.mp4", deep, 96000, 3, "-c:a", "flac", *FRAGMENTS)

CUT = 20011
for rate, codec in ((44100, "mp3"), (44100, "aac"), (48000, "opus")):
    whole = tones(50100, rate)
    halves = {"a": whole[: 2 * CUT], "b": whole[2 * CUT :]}
    suffix = {"mp3": "mp3", "aac": "aac.m4a", "opus": "opus"}[codec]
    options = {
        "mp3": ["-c:a", "libmp3lame", "-q:a", "4"],
        # ffmpeg's default AAC coder is far off at the start of a tone.
        "aac": "-b:a 128k -aac_coder fast -aac_tns 0 -aac_pns 0 -aac_is 0".split(),
        "opus": ["-b:a", "96k"],
    }[codec]
    for name, part in halves.items():
        encode(f"{name}.{suffix}", part, rate, 2, *options)

long = [t // 2 + n for t, n in zip(tones(100000, 44100), noise(100000, 3000))]
encode("long.mp3", long, 44100, 2, "-c:a", "libmp3lame", "-q:a", "7")
# Symphonia fills AAC's substituted noise with its own random numbers, which
# would make two decodes of the same frame differ.
encode("long.aac.m4a", long, 44100, 2, "-b:a", "64k", "-aac_pns", "0")
encode("long.aac", long, 44100, 2, "-b:a", "64k", "-aac_pns", "0")
encode("long.opus", long[: 2 * 96000], 48000, 2, "-b:a", "48k")
encode("long.ogg", long, 44100, 2, "-c:a", "libvorbis", "-q:a", "1")
