#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
tests/check-bridge
export OPUS_PREFIX="${OPUS_PREFIX:-$(brew --prefix opus)}"
if [[ ! -f "$OPUS_PREFIX/lib/libopus.a" ]]; then
    echo "Install Opus with brew install opus or set OPUS_PREFIX to its installation directory." >&2
    exit 1
fi
apps="${FROSTLIGHT_APP_DIR:-$HOME/Applications}"
mkdir -p "$apps"
stage=$(mktemp -d "$apps/.frostlight.XXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/frostlight.app"
mkdir -p "$app/Contents/MacOS"
cp mac/Info.plist "$app/Contents/"
version=$(sed -n 's/^version = "\([0-9][0-9.]*\)"$/\1/p' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Expected a numeric release version" >&2; exit 1; }
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
mkdir -p "$app/Contents/Resources"
cp LICENSE THIRD_PARTY_NOTICES.md "$app/Contents/Resources/"
if [[ -n ${MACOSX_DEPLOYMENT_TARGET:-} ]]; then
    plutil -replace LSMinimumSystemVersion -string "$MACOSX_DEPLOYMENT_TARGET" "$app/Contents/Info.plist"
fi
clang -fobjc-arc -Wall -I"$OPUS_PREFIX/include" tests/audio.m mac/Audio.m \
    "$OPUS_PREFIX/lib/libopus.a" -framework Cocoa -framework CoreMedia -o "$stage/audio-test"
"$stage/audio-test"
for test in rate corners display; do
    clang -Wall -Wextra -Werror "tests/$test.c" -o "$stage/$test-test"
    "$stage/$test-test"
done
clang -Wall -Wextra -Werror tests/window.c -framework CoreGraphics -o "$stage/window-test"
"$stage/window-test"
clang -Wall -Wextra -Werror tests/privacy.c -framework CoreGraphics -lm -o "$stage/privacy-test"
"$stage/privacy-test"
clang -fobjc-arc -Wall -Wextra -Werror tests/privacy-session.m -framework Cocoa -framework QuartzCore \
    -o "$stage/privacy-session-test"
"$stage/privacy-session-test" denied
"$stage/privacy-session-test" lost
"$stage/privacy-session-test" worker-death
"$stage/privacy-session-test"
clang -fobjc-arc -Wall -Wextra -Werror tests/login-focus.m -framework Cocoa -framework SystemConfiguration -framework IOKit \
    -o "$stage/login-focus-test"
"$stage/login-focus-test"
clang -fobjc-arc -Wall tests/setup.m -framework Cocoa -framework SystemConfiguration -o "$stage/setup-test"
"$stage/setup-test"
clang -fobjc-arc -Wall tests/clipboard.m -framework Cocoa -o "$stage/clipboard-test"
"$stage/clipboard-test"
cargo test --locked
cargo build --locked --release
cp "${CARGO_TARGET_DIR:-target}/release/frostlight" "$app/Contents/MacOS/frostlight"
# Keep a stable development signature when available. No developer account required.
ln -s frostlight "$app/Contents/MacOS/Beam"
ln -s frostlight "$app/Contents/MacOS/wormlight"
identity="${FROSTLIGHT_SIGN:-${WORMLIGHT_SIGN:-${BEAM_SIGN:-}}}"
if [[ -z "$identity" ]]; then
    identity=$(security find-identity -v -p codesigning | awk '/"Apple Development:/ {print $2; exit}') || identity=""
fi
codesign --force --sign "${identity:--}" "$app"
codesign --verify --strict "$app"

# Older SSH clients and a loaded desktop agent may still use either previous path.
destination="$apps/frostlight.app"
for existing in "$destination" "$apps/wormlight.app" "$apps/Beam.app"; do
    if [[ -L "$existing" ]]; then
        target=$(readlink "$existing")
        [[ "$existing" != "$destination" && ( "$target" == frostlight.app ||
            ( "$existing" == "$apps/Beam.app" && "$target" == wormlight.app ) ) ]] ||
            { echo "Unrelated symlink at $existing" >&2; exit 1; }
    elif [[ -e "$existing" ]]; then
        [[ $(plutil -extract CFBundleIdentifier raw "$existing/Contents/Info.plist") == com.bgub.beam ]] ||
            { echo "Unrelated app at $existing" >&2; exit 1; }
        codesign --verify --strict "$existing"
        # Inferred requirements can start with "# designated". Only an ad hoc
        # signature's hash changes on every rebuild without a signer to check.
        requirement=$(codesign -dr- "$existing" 2>&1 | sed -En 's/^(# )?designated => //p')
        [[ -n "$requirement" ]] || { echo "Cannot read signing requirement for $existing" >&2; exit 1; }
        signature=$(codesign -dv "$existing" 2>&1 | sed -n 's/^Signature=//p')
        if [[ "$requirement" != cdhash\ * || "$signature" != adhoc ]]; then
            codesign --verify -R="$requirement" "$app"
        fi
    fi
done
for name in wormlight Beam; do
    ln -s frostlight.app "$stage/$name.app"
    chflags -h hidden "$stage/$name.app"
done
if [[ -d "$destination" ]]; then mv "$destination" "$stage/previous.app"; fi
if ! mv "$app" "$destination"; then
    if [[ -d "$stage/previous.app" ]]; then mv "$stage/previous.app" "$destination"; fi
    exit 1
fi
for name in wormlight Beam; do
    legacy="$apps/$name.app"
    if [[ -L "$legacy" ]]; then
        mv -fh "$stage/$name.app" "$legacy"
    else
        if [[ -d "$legacy" ]]; then mv "$legacy" "$stage/$name.previous"; fi
        if ! mv "$stage/$name.app" "$legacy"; then
            if [[ -d "$stage/$name.previous" ]]; then mv "$stage/$name.previous" "$legacy"; fi
            exit 1
        fi
    fi
done
echo "Installed $destination. Open frostlight.app to set up this Mac."
