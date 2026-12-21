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
cp crates/frostlight-mac/mac/Info.plist "$app/Contents/"
version=$(sed -n 's/^version = "\([0-9][0-9.]*\)"$/\1/p' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Expected a numeric release version" >&2; exit 1; }
plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
mkdir -p "$app/Contents/Resources"
cp LICENSE THIRD_PARTY_NOTICES.md "$app/Contents/Resources/"
if [[ -n ${MACOSX_DEPLOYMENT_TARGET:-} ]]; then
    plutil -replace LSMinimumSystemVersion -string "$MACOSX_DEPLOYMENT_TARGET" "$app/Contents/Info.plist"
fi
tests/run-mac
cargo test --locked -p frostlight-proto -p frostlight-mac
cargo build --locked --release -p frostlight-mac
cp "${CARGO_TARGET_DIR:-target}/release/frostlight" "$app/Contents/MacOS/frostlight"
# Keep a stable development signature when available. No developer account required.
identity="${FROSTLIGHT_SIGN:-}"
if [[ -z "$identity" ]]; then
    identity=$(security find-identity -v -p codesigning | awk '/"Apple Development:/ {print $2; exit}') || identity=""
fi
codesign --force --sign "${identity:--}" "$app"
codesign --verify --strict "$app"

destination="$apps/frostlight.app"
if [[ -L "$destination" ]]; then
    echo "Unrelated symlink at $destination" >&2
    exit 1
elif [[ -e "$destination" ]]; then
    [[ $(plutil -extract CFBundleIdentifier raw "$destination/Contents/Info.plist") == com.bgub.beam ]] ||
        { echo "Unrelated app at $destination" >&2; exit 1; }
    codesign --verify --strict "$destination"
    # Inferred requirements can start with "# designated". Only an ad hoc
    # signature's hash changes on every rebuild without a signer to check.
    requirement=$(codesign -dr- "$destination" 2>&1 | sed -En 's/^(# )?designated => //p')
    [[ -n "$requirement" ]] || { echo "Cannot read signing requirement for $destination" >&2; exit 1; }
    signature=$(codesign -dv "$destination" 2>&1 | sed -n 's/^Signature=//p')
    if [[ "$requirement" != cdhash\ * || "$signature" != adhoc ]]; then
        codesign --verify -R="$requirement" "$app"
    fi
fi
if [[ -d "$destination" ]]; then mv "$destination" "$stage/previous.app"; fi
if ! mv "$app" "$destination"; then
    if [[ -d "$stage/previous.app" ]]; then mv "$stage/previous.app" "$destination"; fi
    exit 1
fi
echo "Installed $destination. Open frostlight.app to set up this Mac."
