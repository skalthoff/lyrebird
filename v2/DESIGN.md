# Lyrebird v2

A music player for one setup: a personal Jellyfin library, Sennheiser HDB 630
headphones and an M5 MacBook Pro. v1 tried to be a native client for every
platform. v2 drops that, and spends the effort on getting the right samples to
these headphones and on making a library of about 160,000 tracks feel instant.

v2 shares no code with v1 and lives in this folder until it replaces it.

## What was wrong with v1

Found by reading v1's code; none of it was measured on a Mac.

- The default quality asked the server for at most 320 kbps, so lossless files
  arrived as MP3.
- Gapless playback was undone at every track end: the queue player had already
  moved on, and the app then built a new player and started the track again.
- Nothing ever set the device's sample rate, so "exclusive mode" still
  resampled.
- Sorting, filtering and smart playlists covered only the rows loaded so far.
- The queue had two owners, and the one on screen was never filled.
- One view model held all state, and its status changed every second.

## Decisions

**One engine, one timeline.** A worker thread places tracks on a timeline that
counts frames, converts and processes them, then fills a lock-free ring. The
device callback only copies. The next track is decoded into the same stream, so
a gapless join is just the next frame. Position counts frames the device has
taken. Each track has its own decoding thread, so a stalled download holds up
only its own track.

**Our own resampler.** It is one polyphase filter, small enough to read, and it
can start on any frame. That is what makes a seek land on the exact sample.

**Rust below, SwiftUI above.** Everything down to the device callback is Rust,
because that part can then be tested sample by sample on Linux with a simulated
device. Swift does windows, media keys and the Keychain. The two meet in one
narrow, asynchronous interface that is never called from the audio thread.

**Only original files.** There is no bitrate setting. The engine plays FLAC,
ALAC, WAV, AIFF, MP3, AAC, Vorbis and Opus. It doesn't play Monkey's Audio,
WavPack, Windows Media, HE-AAC or copy-protected files. Those fail with the
reason, and the next track plays. After a few failures in a row
playback stops. When the connection is what failed, it stays on the track, ready
to go on.

**The library is local.** Every list, count and search is a query on a local
database that mirrors the whole catalogue. The network only keeps it fresh.
Jellyfin records plays on tracks and never on albums, so an album's plays are
counted from its tracks.

**Nothing the listener does is lost.** Favourites and listens go to an outbox on
disk first, and leave it only once the server itself has confirmed them. A
hotspot's sign-in page doesn't count as an answer. A damaged database is
replaced, and its outbox is kept.

**Don't believe a list that would empty the library.** The server offers no list
of deletions, so v2 compares ids once a day. If that would remove most of the
library, it waits for the server to say the same thing twice.

**Say what is true about the signal.** The player shows whether the samples were
changed and what the last link does to them. "Bit-exact" means unchanged up to
the headphones; they always run their own processing after that.

## The headphones

| Route | What the Mac sends | What reaches the headphones |
|---|---|---|
| USB-C cable | PCM, up to 24-bit/96 kHz | The same: the only lossless route |
| BTD 700 dongle | PCM, up to 24-bit/96 kHz | aptX Adaptive, which is lossy |
| The Mac's Bluetooth | AAC | AAC |
| Analog cable | Analog | Digitised again inside the headphones |

- One owner's Mac lists the HDB 630 over USB as 44.1 kHz at **16 bits only**,
  48 kHz at 16 or 24, and 96 kHz at 24 only. A 24-bit/44.1 kHz file therefore
  can't pass through unchanged; it is resampled to 96 kHz and shown as such. The
  planner reads the real list from the device every time.
- Files above 96 kHz are converted by Lyrebird, not by the system mixer.
- macOS 26 broke rate switching for some USB DACs. Switching is a state machine
  that waits for the device to confirm, and "Fixed 96 kHz" never switches.
- No published measurement-based correction fits these headphones: moving the
  cups shifts 2 kHz by about 8 dB. EQ starts flat.
- Loudness matching is off by default, because it rules out bit-exact output.

## Layout

| Crate | Job |
|---|---|
| `lyre-model` | Shared types |
| `lyre-signal` | Output planning, EQ, gain, limiter, dither. Pure |
| `lyre-engine` | Decoding, resampling, the timeline, the simulated device |
| `lyre-output` | Core Audio, route detection, the dongle's status |
| `lyre-library` | The local mirror: SQLite, search, outbox |
| `lyre-server` | HTTP, the audio cache, the push socket |
| `lyre-core` | Queue, sync and playback behind one facade |
| `lyre-ffi` | The Swift interface |
| `lyre-bindgen` | Writes the Swift bindings while building |
| `app/` | The SwiftUI app |

## Targets

| | Target | Checked by |
|---|---|---|
| First page of any list, 160,000 tracks | under 10 ms | test |
| Search as you type | under 30 ms | test |
| Bit-exact output where the device allows | every sample equal | test |
| Gapless join | no frame added or lost | test |
| Real-time callback | no allocation, no lock | test |
| Work while paused | no timers | by hand |

## Needs the real hardware

None of this can be checked on a build server:

- the format list of this HDB 630, its rate switching, and exclusive mode;
- that unplugging the headphones pauses, and never moves to the speakers;
- whether 24-bit samples survive the system's conversion to integers;
- the dongle's status reports on its current firmware;
- energy use.
