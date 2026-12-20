# Install Frostlight

Use matching, trusted source on both computers. This is a source alpha.
The local packages below are for testing. Binary redistribution and the
dependency license review are pending. A checksum detects corruption only
when compared with a value you trust independently.

## Mac mini

Use macOS 15 or newer with a signed-in desktop, Xcode Command Line Tools,
Rust and Cargo 1.99+, Python 3 and Opus. From the source root, run

```sh
brew install opus
./build.sh
open -n "$HOME/Applications/frostlight.app"
```

For a custom static Opus build, set `OPUS_PREFIX` to its prefix containing
`include/opus` and `lib/libopus.a`. The script tests and verifies the bundle,
uses an available Apple Development identity or signs ad hoc, and keeps
older app paths working. Set `FROSTLIGHT_SIGN=-` to force local ad hoc
signing. Reuse the same identity on upgrades to help preserve permissions.

1. Allow **Screen & System Audio Recording** for Frostlight. For keyboard
   and pointer control also allow **Accessibility**. Reopen the app after
   changing permissions.
2. In **System Settings → General → Sharing**, enable **Remote Login**
   for the signed-in account only. This grants shell access to that account.
   Use a trusted LAN or private VPN. Keep SSH off the public internet.
3. Note the displayed account and hostname. In Terminal on the Mac, run
   `./connect fingerprint` from the source root, or
   `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`. Save the displayed
   ED25519 fingerprint for the first SSH connection.
4. Close setup and keep the Mac awake and signed in. For first use, leave it
   unlocked. Both computers share the Mac's screen, input focus and clipboard.
   Use a test document without sensitive content.

## macOS client

A second Mac can view and control any host Mac over SSH, with hardware
VideoToolbox H.264 decoding, native `NSPasteboard` clipboard/file transfers,
the GPUI app palette and Spotlight-indexed app pins under
`~/Applications/Frostlight Apps`.

Install Xcode Command Line Tools, Rust and Cargo 1.99+, Python 3 and the
Homebrew client libraries:

```sh
brew install cmake pkg-config sdl3 ffmpeg cairo opus
./install-macos
export PATH="$HOME/.local/bin:$PATH"
```

This installs `~/.local/bin/frostlight` and `~/.local/lib/frostlight/` (with an
ownership receipt at `~/.local/lib/frostlight/.install.json`) without modifying
`~/Applications/frostlight.app`, so a Mac can act as both host and client.
Connections use direct SSH by default and never spawn an unsupervised
background daemon; if you want resident SSH connection reuse, run
`frostlight manager serve` in the foreground (or load an opt-in `launchd` user
agent at `~/Library/LaunchAgents/com.bgub.frostlight.manager.plist`) and stop
it with `frostlight manager stop`. To forward system-reserved Command shortcuts
such as `Cmd+Tab` and `Cmd+Space` to the remote Mac when shortcut capture or
fullscreen is active, grant **Accessibility** to your terminal or client
process on the client Mac (Frostlight always keeps `Ctrl+Shift+Esc`,
`Ctrl+Shift+F12`, `Ctrl+Shift+M` and `Ctrl+Shift+Enter` local). To uninstall
the macOS client, run `./install-macos --uninstall`.

## Linux Wayland

Use a Wayland desktop, Bash on PATH, Python 3.9+, OpenSSH and Rust with
Cargo 1.99 or newer. Check `rustc --version` and `cargo --version` first.
Use [rustup](https://rustup.rs/) if the distribution compiler is older.
A C/C++ toolchain, CMake, pkg-config and desktop-file-utils are needed to
build and test. The package lists below are starting points for a normal
desktop install. They don't establish support for every device or compositor.
The Wayland launcher links both xkbcommon and xkbcommon-x11 through GPUI.

**Debian 13 and Ubuntu 26.04**

```sh
sudo apt install build-essential cmake pkg-config python3 openssh-client \
    desktop-file-utils libsdl3-dev libcairo2-dev libavcodec-dev libavutil-dev \
    libopus-dev libssl-dev libwayland-dev libfontconfig-dev libxkbcommon-dev \
    libxkbcommon-x11-dev libvulkan-dev
```

**Fedora 44**

```sh
sudo dnf install gcc gcc-c++ make cmake pkgconf-pkg-config python3 openssh-clients \
    desktop-file-utils SDL3-devel cairo-devel libavcodec-free-devel libavutil-free-devel \
    opus-devel openssl-devel wayland-devel fontconfig-devel libxkbcommon-devel \
    libxkbcommon-x11-devel vulkan-devel
```

Check the [decoder requirements](decoder.md) before building on Fedora.
A successful FFmpeg command with OpenH264 does not guarantee immediate frames
and correct colors in Frostlight. Follow the native H.264 instructions there.

**Arch Linux**

```sh
sudo pacman -S --needed base-devel cmake python openssh openssl desktop-file-utils \
    sdl3 cairo ffmpeg opus wayland fontconfig libxkbcommon libxkbcommon-x11 vulkan-icd-loader
```

The app palette needs working Vulkan drivers. The SDL window picker can run
without Vulkan. Both ship together. For software rendering, install Mesa's
DRI drivers with their dependencies (`libgl1-mesa-dri` on Debian and Ubuntu,
`mesa-dri-drivers` on Fedora). Hyprland, systemd, D-Bus and a tray are
optional. For clipboard support install wl-clipboard and coreutils. For the
file drag shelf add PyGObject and GTK 3. For notifications add notify-send.

### Check native dependencies

```sh
pkg-config --atleast-version=3.2.0 sdl3
pkg-config --modversion sdl3 libavcodec libavutil
```

Frostlight needs SDL **3.2.0 or newer** with Wayland support. If your
distribution lacks suitable headers or libraries, use a trusted SDL3 release
and install its [Linux dependencies](https://wiki.libsdl.org/SDL3/README-linux),
including Wayland, wayland-protocols and libxkbcommon development files.
From that release's source directory, use [SDL's CMake build](https://wiki.libsdl.org/SDL3/README-cmake)
with a private prefix. Confirm the configure summary shows Wayland enabled.

```sh
prefix="$HOME/.local/opt/sdl3"
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" \
    -DCMAKE_INSTALL_LIBDIR=lib -DSDL_WAYLAND=ON -DSDL_SHARED=ON
cmake --build build --parallel 2
cmake --install build
export PKG_CONFIG_PATH="$prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
export LD_LIBRARY_PATH="$prefix/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
pkg-config --atleast-version=3.2.0 sdl3
pkg-config --cflags --libs sdl3
test -r "$prefix/include/SDL3/SDL.h"
```

Check that the printed include and library paths point to this prefix. Keep
these variables set for the install. The graphical launcher and user manager
may not inherit a terminal's `LD_LIBRARY_PATH`. For a machine-local source
install, you can embed the runtime path before building instead. Use a
prefix without spaces, colons or commas that only you can write.

```sh
unset CARGO_ENCODED_RUSTFLAGS
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-Wl,-rpath,$prefix/lib"
```

### Install as your own user

From the Frostlight source root, run

```sh
./install-linux
export PATH="$HOME/.local/bin:$PATH"
ldd "$HOME/.local/lib/frostlight/frostlight" | grep -E 'SDL3|avcodec|avutil'
```

Check that the viewer loads the intended libraries. Keep the bin directory
on PATH in new terminals. The installer runs locked release builds and
tests. Commands go in `~/.local/bin` and helpers in `~/.local/lib/frostlight`.
Menu entries and the systemd user unit go under `$XDG_DATA_HOME/applications`
and `$XDG_DATA_HOME/systemd/user`. Empty or relative XDG data and config
paths fall back to `~/.local/share` and `~/.config`.

Installation never starts or enables services. Without systemd, ordinary
connections use direct SSH. For connection reuse, `frostlight manager serve`
runs in the foreground with a private `XDG_RUNTIME_DIR`. The optional tray
needs PyGObject, Gio, a session bus and a compatible panel.

## Verify SSH and open an app

With a working, verified SSH alias, skip key creation and use that alias
in place of `studio`. Otherwise, create a dedicated key on Linux only if the
file names are free. Choose a passphrase and keep the private key on Linux.

```sh
mkdir -p -m 700 ~/.ssh
ssh-keygen -t ed25519 -f ~/.ssh/frostlight_ed25519
```

Add a new alias in `~/.ssh/config`. Replace the example host and account
with the Mac's values. A `.local` name needs multicast DNS. Use a reachable
LAN or VPN address if needed. A custom `Port` belongs in this block too.

```sshconfig
Host studio
    HostName studio.local
    User sam
    IdentityFile ~/.ssh/frostlight_ed25519
    IdentitiesOnly yes
```

Install only the public key. At the first SSH prompt, compare the **entire**
ED25519 fingerprint with the one displayed locally on the Mac. Stop on a
mismatch, a changed key, or a different key type. Check the address and the
Mac before proceeding. Never turn off verification.

```sh
ssh-copy-id -o HostKeyAlgorithms=ssh-ed25519 -i ~/.ssh/frostlight_ed25519.pub studio
ssh-add ~/.ssh/frostlight_ed25519
```

Load the key in the agent available to your graphical session. Now run

```sh
frostlight doctor studio
```

The diagnostic accepts an SSH alias, hostname or `user@host`. First it runs
the local viewer's [H.264 self-test](decoder.md). If that succeeds it opens
a fresh, strict, noninteractive SSH connection and requests only host status.
This can start the Mac's background query host. It saves no machine, issues
no input and changes no keys. Exit 0 means capture is permitted, including
view-only access. Exit 1 means a local, connection or capture check failed. Exit 2
means invalid arguments. A successful check doesn't test streaming or Vulkan.

- For a name or network failure, check the VPN, address, Remote Login and
  whether the Mac is awake. For authentication errors, check the user, key
  and `ssh-add -l` in the desktop session.
- For a missing host, install the Mac app in the SSH account's
  `~/Applications`. For permission errors, reopen setup on the Mac.
- To isolate an SSH issue, run
  `ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes studio true`.

Run `frostlight launcher` and enter the same destination. In **Apps**, select
**TextEdit** and press Enter. **Ctrl+P** pins or unpins an app in the Linux
app menu.

The default `FROSTLIGHT_LAUNCHER=auto` can fall back to the SDL picker if
the palette fails at startup. Use `gpui` to require the palette. To use SDL
directly, open TextEdit on the Mac first, then save the destination once
if necessary and choose the window.

```sh
frostlight launcher --add-machine studio
FROSTLIGHT_LAUNCHER=sdl frostlight --machine studio launcher
```

**Ctrl+Shift+Esc** disconnects and leaves the Mac app open.

## Upgrade, roll back or uninstall

Close viewers and the launcher first. If the connection manager is running,
use `frostlight manager stop` after streams end. Back up the Frostlight
config and data directories and keep the previous matching source or local
packages. Upgrade both ends with the same install commands. Re-run the
diagnostic. To roll back, reinstall the previous pair and restore your
backup if needed.

- Legacy wormlight and Beam settings and icons are copied once. Existing
  Frostlight directories take precedence. Owned pins keep their IDs and
  machine selectors. Old aliases are retained where available.
- The core build excludes the experimental Apple session helper. Before
  switching from a full development build, stop any active Apple session
  with that build, check the Mac's lock state and disable its opt-in if
  desired. Core ignores the old helper and flag. Restoring a full build
  may reactivate that preference. An upgrade does not stop running sessions.
- On Linux run `./install-linux --uninstall` from source or the extracted
  package with the same HOME and XDG paths. The installer checks its
  `~/.local/lib/frostlight/.install.json` receipt. It skips changed files,
  leaves settings, icons, pins, SSH keys and aliases in SSH config intact,
  and never recursively removes user directories. Unpin apps before removal
  if desired. For an older install without a receipt, upgrade first.
  If an upgrade reports a collision, inspect and move your edited file to
  a safe backup, then retry.
- On the Mac close setup, disconnect clients and let any idle host exit.
  Move only the installed `~/Applications/frostlight.app` to Trash. Remove
  the hidden `wormlight.app` and `Beam.app` links only after checking with
  `ls -l` that they point to that app. Review privacy grants and Remote Login
  manually. Keep any access still needed for other work.

## Build and check local packages

Run from a reviewed source export. From a development checkout,
`scripts/alpha-source export NEW_DIRECTORY` creates a new directory outside
the checkout. Transfer it privately to the build machines. Check version
and lockfiles before building. Keep each release in a fresh output directory.

### Linux

```sh
tests/doctor
tests/install-linux
./install-linux --package "$PWD/dist"
cd dist
sha256sum -c ./*.tar.gz.sha256
tar -xzf ./*.tar.gz
cd frostlight-*-linux-*/
./install-linux
```

The package command builds and tests the core release without installing
it. It produces `frostlight-VERSION-linux-ARCH.tar.gz` and a SHA-256 sidecar.
The archive uses fixed metadata and an explicit file list. It contains the
installer, viewer, launcher, scripts, desktop and service templates, this
guide, the decoder guide, license, notices and internal checksums. It excludes the optional
Apple helper, credentials and machine settings.

To reuse a trusted local build, copy the archive and checksum to an empty
directory, check against the original build machine and follow the commands
from `sha256sum` onward. Use the same architecture and compatible distribution
and shared libraries. The installed commands need Bash, Python, coreutils,
OpenSSH and runtime libraries. The installer checks hashes, architecture,
both executable profiles and the viewer self-test before copying files.
It also validates desktop entries when desktop-file-utils is available.
A local package uses the target machine's libraries. It doesn't bundle SDL
or FFmpeg. Build from source when the runtime libraries differ. Remove
private runtime paths from build flags before packaging. The builder
rejects embedded paths to your home, source tree or Cargo registry.

For developers, `./deploy SSH_DESTINATION` stages the reviewed core export
on a trusted Linux machine and installs there, caching builds under
`$XDG_CACHE_HOME/frostlight/deploy` (default `~/.cache/frostlight/deploy`).
Only a private development checkout can run `./deploy --full SSH_DESTINATION`.
That mode also transfers the experimental Linux helper sources. Keep it off
release machines and out of release packages.

### macOS

```sh
./packaging/macos "$PWD/dist"
cd dist
shasum -a 256 -c ./*.zip.sha256
ditto -x -k ./*.zip check
codesign --verify --deep --strict check/frostlight.app
plutil -p check/frostlight.app/Contents/Info.plist
```

This creates `frostlight-VERSION-macos-ARCH-adhoc.zip` and its checksum.
The builder uses a temporary target and app directory, signs ad hoc, checks
for non-system dynamic dependencies and verifies the extracted bundle. It
never installs to Applications, starts the host, selects a personal signing
identity or submits anything. The default minimum OS matches the builder's
major and minor version. For an older deployment target, build all native
dependencies including static Opus for that target, set
`MACOSX_DEPLOYMENT_TARGET` and test on that OS. Do not distribute the ad hoc
ZIP or bypass Gatekeeper. For normal use build from source on the target Mac.

### Developer ID release checklist

Only an authorized maintainer should proceed after reviewing redistribution
rights, notices, matching source availability, supported OS versions and
clean-machine tests. Bump the release version and Mac bundle build number.
Use a **Developer ID Application** identity from
`security find-identity -v -p codesigning` and a separately provisioned
`notarytool` Keychain profile. Set `DEVELOPER_ID` to the selected certificate
hash and `NOTARY_PROFILE` to that profile's name. Keep credentials out of the
repository and shell history. From the verified extraction above, run

```sh
app=check/frostlight.app
codesign --force --sign "${DEVELOPER_ID:?}" --options runtime --timestamp "$app"
codesign --verify --deep --strict --verbose=2 "$app"
codesign -dv --verbose=4 "$app"
ditto -c -k --keepParent "$app" submission.zip
xcrun notarytool submit submission.zip --keychain-profile "${NOTARY_PROFILE:?}" --wait
```

Check the authority, team, timestamp and runtime flag before submission.
The last command uploads to Apple. Require **Accepted**. Otherwise inspect
`xcrun notarytool log "$SUBMISSION_ID" --keychain-profile "$NOTARY_PROFILE"`
with the returned ID and resolve the findings. Staple the accepted app,
then recreate the ZIP and checksums because stapling changes the bundle.

```sh
xcrun stapler staple "$app"
xcrun stapler validate "$app"
codesign --verify --deep --strict "$app"
spctl --assess --type execute --verbose=4 "$app"
release=${app##*/}
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
arch=$(lipo -archs "$app/Contents/MacOS/frostlight")
zip="frostlight-$version-macos-$arch.zip"
ditto -c -k --keepParent "$app" "$zip"
shasum -a 256 "$zip" > "$zip.sha256"
shasum -a 256 -c "$zip.sha256"
ditto -x -k "$zip" final
xcrun stapler validate "final/$release"
spctl --assess --type execute --verbose=4 "final/$release"
```

Test a quarantined copy on a clean Mac of each supported version. Check the
expected signing team independently and verify first launch, permissions,
SSH and an actual stream. Keep the exact reviewed source with the artifacts.
See Apple's [notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)
and [signing requirements](https://developer.apple.com/documentation/security/resolving-common-notarization-issues).
