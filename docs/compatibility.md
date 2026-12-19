# Client compatibility

Frostlight supports native Linux Wayland and macOS clients against a matching
Mac host. Check your [platform's build dependencies](install.md). A working
setup needs SDL 3.2+, FFmpeg’s native `h264` decoder and a trusted SSH
destination. The GPUI palette uses Vulkan on Linux and Metal on macOS. The SDL
picker can select an open Mac window without the palette.

**macOS client.** Uses VideoToolbox hardware H.264 decoding by default
(`FROSTLIGHT_DECODER=software` forces software decode), native `NSPasteboard`
for text/PNG/file transfers, and `~/Applications/Frostlight Apps` for pinned
shortcuts. System-reserved Command shortcuts (`Cmd+Tab`, `Cmd+Space`, `Cmd+H`,
`Cmd+M`, `Cmd+Q`, `Cmd+\``) are forwarded during fullscreen or shortcut capture
when the client process has macOS Accessibility permission.

**Fedora 44.** The stock `libavcodec-free` build with OpenH264 alone failed
Frostlight’s `--test`. It buffered the first frame and lost BT.709 metadata.
The [private FFmpeg build](decoder.md#private-software-decoder-for-a-local-source-install)
passed without replacing system libraries.

**Headless rendering.** Keep Mesa’s software drivers installed even when
using Pixman. Removing Mesa DRI and LLVM broke rendering in the Debian
guest. Use `libgl1-mesa-dri` on Debian and Ubuntu or `mesa-dri-drivers` on
Fedora.

## Tested configurations

In each rootless ARM64 container below the core release passed `--test`,
the Rust tests and synthetic manager checks. These covered missing services
and reconnecting under both headless compositors with fake SSH.

| ARM64 container | SDL | FFmpeg | Weston | Sway |
| --- | --- | --- | --- | --- |
| Debian 13 | 3.2.10 | 7.1.6 | 14 | 1.10.1 |
| Ubuntu 26.04.1 | 3.4.2 | 8.0.1 | 14 | 1.11 |
| Fedora 44 | 3.4.20 | 7.1.6, private build | 15 | 1.11 |

On **Omarchy ARM64**, private Sway sessions exercised GPUI, SDL fallback
without Vulkan, strict GPUI failure and the default `wayland-0` socket.
Viewer checks also covered Weston with Xwayland available.

On **Debian 13 x86-64 under full QEMU TCG emulation**, a cross-built core
viewer ran as an unprivileged user without systemd. It passed `--test`,
first presentation and reconnect under Weston/Pixman, and two checks for
absent services. The guest kernel was `6.12.122+deb13-cloud-amd64`.

[CI](../.github/workflows/ci.yml) targets x86-64 Debian and Ubuntu with Weston.
Ubuntu also runs Sway, mixed Wayland/Xwayland, launcher and installer checks.
Hosted CI, physical x86 hardware, GPU drivers, sleep and live Mac sessions
remain unverified in this pass. Musl distributions such as Alpine are
untested. X11-only desktops are outside the Wayland target.
See [how to reproduce the checks](../CONTRIBUTING.md#linux).

## What can vary

- **Launcher.** The default `auto` mode can fall back to SDL. Set
  `FROSTLIGHT_LAUNCHER=sdl` for the window picker or `gpui` to require
  the full palette. See [launcher controls](../launcher/LINUX.md).
- **Media.** Missing audio leaves video usable. Force software rendering with
  `SDL_RENDER_DRIVER=software` and [software decoding](decoder.md) with
  `FROSTLIGHT_DECODER=software` to isolate driver issues.
- **Services.** Ordinary streams can use direct SSH without a systemd user
  manager. The [tray](tray.md) needs a session bus and compatible panel.
  Clipboard and file integrations require [additional tools](install.md).
- **Login.** The source alpha uses an unlocked Mac. It excludes experimental
  native Apple sign-in. Existing helper binaries and opt-in files cannot
  enable it in a core build.

## Checks that need a real desktop

Use a supervised test Mac and disposable documents. Record the distribution,
architecture, compositor, GPU, driver, scale, SDL and FFmpeg versions.
Exclude credentials, titles, hosts and clipboard contents from reports.

1. Test GNOME, Plasma and a tiling compositor separately. Open an app and a
   desktop. Check focus, physical Ctrl versus Super, shortcut capture, key
   release on focus changes and both disconnect shortcuts.
2. Move between fractional and integer scales. Check pointer alignment at
   the edges, tiling, fullscreen, remote resize and view-only behavior.
3. Compare software and default rendering. Check audio, mute, clipboard
   permissions and file handoff. Repeat without optional services.
4. Suspend, switch networks and lock the Mac in separate trials. Check
   stale input, fresh frames and reconnection to the same window. Closing
   that window must prevent a replacement receiving input.
5. Supervise [privacy mode](../PRIVACY.md) at the physical Mac. Verify
   blanking, local recovery, lock on exit and no automatic reconnect.
