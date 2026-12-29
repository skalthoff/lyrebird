# Lyrebird v2

A Mac music player for a Jellyfin library, built for Sennheiser HDB 630
headphones and an M5 MacBook Pro. [DESIGN.md](DESIGN.md) says why it is built
the way it is.

## Build it

You need macOS 27, Xcode 27 and [rustup](https://rustup.rs).

```bash
v2/app/Scripts/build-app.sh --release && open v2/app/build/Lyrebird.app
```

It can be installed beside v1: it has its own name in the Keychain and its own
folders. `CODESIGN_IDENTITY` signs it with your certificate; without one, macOS
asks about the Keychain again after every build.

## Test it

Everything except Core Audio and the windows runs on Linux too. From `v2/`:

```bash
cargo test --workspace
```

With the headphones plugged in, this switches them through every format they
offer and puts them back:

```bash
cargo test -p lyre-output -- --ignored
```

This plays real files from a server through simulated headphones, and compares
every sample with the checksum in the file:

```bash
LYREBIRD_TEST_SERVER=https://… LYREBIRD_TEST_USER=… LYREBIRD_TEST_PASSWORD=… \
  cargo test --release -p lyre-core --test live -- --ignored --nocapture
```
