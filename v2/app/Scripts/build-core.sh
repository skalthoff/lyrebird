#!/usr/bin/env bash
# Builds the Rust core for this Mac, with the Swift bindings that call it.
#
#   app/Scripts/build-core.sh            # debug
#   app/Scripts/build-core.sh --release  # tuned to the Mac it runs on
#
# Set LYREBIRD_PORTABLE=1 to build a release that runs on every Apple Silicon
# Mac.
set -euo pipefail

V2="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
APP="$V2/app"
TARGET="aarch64-apple-darwin"
PROFILE="debug"
FLAGS=()
case "${1:-}" in
    --release)
        PROFILE="release"
        FLAGS=(--release)
        if [[ -z "${LYREBIRD_PORTABLE:-}" ]]; then
            export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native"
        fi
        ;;
    "") ;;
    *)
        echo "usage: $0 [--release]" >&2
        exit 2
        ;;
esac
export MACOSX_DEPLOYMENT_TARGET=27.0
OUT="${CARGO_TARGET_DIR:-$V2/target}/$TARGET/$PROFILE"

cd "$V2"
cargo build "${FLAGS[@]+"${FLAGS[@]}"}" --target "$TARGET" -p lyre-ffi

GENERATED="$APP/build/generated"
rm -rf "$GENERATED"
mkdir -p "$GENERATED/headers" "$APP/Sources/LyrebirdCore"
RUSTFLAGS="" cargo run --quiet -p lyre-bindgen -- generate "$OUT/liblyrebird.dylib" \
    --language swift --no-format --out-dir "$GENERATED"
mv "$GENERATED/LyrebirdFFI.h" "$GENERATED/headers/"
mv "$GENERATED/LyrebirdFFI.modulemap" "$GENERATED/headers/module.modulemap"
mv "$GENERATED/LyrebirdCore.swift" "$APP/Sources/LyrebirdCore/"

rm -rf "$APP/build/LyrebirdFFI.xcframework"
xcodebuild -create-xcframework \
    -library "$OUT/liblyrebird.a" -headers "$GENERATED/headers" \
    -output "$APP/build/LyrebirdFFI.xcframework"
