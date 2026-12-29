#!/usr/bin/env bash
# Builds Lyrebird.app into app/build.
#
#   app/Scripts/build-app.sh            # debug
#   app/Scripts/build-app.sh --release
#
# Set CODESIGN_IDENTITY to sign with a real certificate. Without one the app
# is signed for this Mac only, and macOS asks about the Keychain again after
# every build.
set -euo pipefail

APP="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILE="debug"
[[ "${1:-}" == "--release" ]] && PROFILE="release"

"$APP/Scripts/build-core.sh" "$@"
swift build --package-path "$APP" -c "$PROFILE"

BUNDLE="$APP/build/Lyrebird.app"
rm -rf "$BUNDLE"
mkdir -p "$BUNDLE/Contents/MacOS" "$BUNDLE/Contents/Resources"
cp "$(swift build --package-path "$APP" -c "$PROFILE" --show-bin-path)/Lyrebird" "$BUNDLE/Contents/MacOS/"
cp -R "$APP/Resources/Fonts" "$APP/Resources/AppIcon.icns" "$BUNDLE/Contents/Resources/"
cp "$APP/Resources/Info.plist" "$BUNDLE/Contents/"
if BUILD="$(git -C "$APP" rev-list --count HEAD 2>/dev/null)"; then
    plutil -replace CFBundleVersion -string "$BUILD" "$BUNDLE/Contents/Info.plist"
fi

codesign --force --options runtime --sign "${CODESIGN_IDENTITY:--}" "$BUNDLE"
echo "$BUNDLE"
