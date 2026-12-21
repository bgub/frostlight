# How Frostlight opens a Mac window

A pinned shortcut identifies the Mac and app. The signed host resolves the
target. If several windows match, the user chooses one. A mirror reconnects
by window ID and owner process. Reopening an app may require a new selection.

```text
Linux / Wayland                       macOS login session
launcher ── SSH queries ───────────► bridge ──► signed query host
pin or launcher ──► SDL viewer ◄──── SSH ─────► signed stream worker
```

## Launch and discovery

The [launcher](crates/frostlight-launcher/src/main.rs) can start the GPUI palette or hand
selection to the [SDL window picker](crates/frostlight-linux/src/viewer/picker.rs). The palette
can exit while the viewer runs. [LaunchIntent](crates/frostlight-session/src/connection.rs) carries
machine choices through handoffs. See [Linux integration](crates/frostlight-launcher/LINUX.md).

The [Linux manager](docs/manager.md) can reuse verified SSH connections
and briefly cache catalogs. Direct SSH also works. The [Mac bridge](crates/frostlight-mac/src/host.rs)
routes repeated [resident requests](docs/resident-host.md) to a
[query service](crates/frostlight-mac/src/host/service.rs) over a same-user socket. A lost reply
must never trigger another app launch.

## Streaming and control

Each mirror has a worker, encoder and input state. They share the Mac login,
pointer, focus and clipboard. [FROST2](docs/transport.md) carries media and
[paced transfers](docs/pacing.md) over QUIC or OpenSSH. The host blocks input
and resizing on view-only streams. See [Sessions, displays, and remote unlock](docs/sessions.md)
for how `frostlight Stage` and the optional Apple Screen Sharing control
channel work.

[ScreenCaptureKit and VideoToolbox](crates/frostlight-mac/mac/Video.m) produce H.264 video.
[Rate control](docs/adaptive.md) uses frame size, queueing and decode
acknowledgements. The [FFmpeg decoder](docs/decoder.md) preserves reference
order. [SDL](crates/frostlight-linux/src/viewer/display.rs) presents the newest frame. The viewer
maps input to the presented geometry and the host rejects stale presses.
Opus carries 48 kHz stereo audio.

[Bridge.h](crates/frostlight-mac/mac/Bridge.h) defines Rust and Objective-C ownership. On Linux,
[native/codec.c](crates/frostlight-linux/native/codec.c) isolates FFmpeg layout details.
