# Frostlight — Agent Guide

Frostlight streams a macOS desktop or individual macOS windows to Linux (Wayland/Hyprland/SDL) over SSH-bootstrapped QUIC (`FROST2`) with optional clean-room remote unlock via Apple Screen Sharing.

## Workspace layout

- `crates/frostlight-proto` — Shared `FROST2` wire framing, `protocol.h`, and SSH-bootstrapped QUIC transport (`quinn`/`rustls`).
- `crates/frostlight-session` — Shared Linux-side settings (`machines.json`), SSH transport helpers, and `frostlight-manager` IPC client.
- `crates/frostlight-mac` — macOS host binary & Objective-C bridge (`mac/`): ScreenCaptureKit capture, VideoToolbox H.264 encode, CoreAudio/Opus, Accessibility/CGEvent input, query service, and unlock console/probe helpers.
- `crates/frostlight-linux` — Linux viewer (SDL + FFmpeg VA-API/software decode + Cairo overlays), CLI entrypoint (`frostlight`), and persistent SSH connection manager (`frostlight-manager`).
- `crates/frostlight-launcher` — GPUI application/window launcher (`frostlight-launcher`).
- `crates/frostlight-unlock` — Clean-room MPL-2.0 remote Mac unlock (`frostlight-unlock`: RFB/SRP-6a + encrypted Screen Sharing control channel + dynamic HiDPI virtual display).
- `linux/` — Installed helper scripts and desktop/systemd files (`frostlight-password`, `frostlight-tray`, `frostlight-drop`, `frostlight-manager.service`, `frostlight.desktop`).

## Build, test, and deploy

- **macOS host:** `./build.sh` (runs bridge check, Objective-C tests, Rust unit tests, builds release `~/Applications/frostlight.app`, signs it).
  - Verify also: `./tests/check-bridge`, `./tests/run-mac`, `cargo clippy --locked --all-targets -p frostlight-proto -p frostlight-mac -- -D warnings`.
- **Linux client (remote deploy to a Linux box over SSH):** `./scripts/dev/deploy <host>` (rsyncs source, builds release binaries, runs tests, installs into `~/.local/{bin,lib/frostlight}`).
  - Full Linux verification: `cargo test --locked -p frostlight-proto -p frostlight-session -p frostlight-linux -p frostlight-launcher -p frostlight-unlock`, `cargo clippy --locked --all-targets -p frostlight-proto -p frostlight-session -p frostlight-linux -p frostlight-launcher -p frostlight-unlock -- -D warnings`, `python3 -m unittest discover -s tests`, `./tests/tray`, `./tests/install-linux`.
- **Release manifest & preflight:** Every tracked file in git must match `scripts/alpha-source.files` (sorted with `LC_ALL=C`). Run `python3 scripts/release-preflight --release` after adding, renaming, or removing any tracked file.

## Hard invariants

- **macOS TCC identity:** Keep `CFBundleIdentifier = com.bgub.beam` in `crates/frostlight-mac/mac/Info.plist`, `build.sh`, and `crates/frostlight-mac/mac/Catalog.m`, and `/tmp/beam-{uid}` in `crates/frostlight-mac/src/host/service.rs`. Changing the bundle ID invalidates users' Screen Recording / Accessibility grants.
- **Rust ↔ Objective-C bridge:** Every `extern "C"` declaration in `crates/frostlight-mac/src/` must match `crates/frostlight-mac/mac/Bridge.h`. Verified by `./tests/check-bridge`.
- **Licensing / clean-room:** All public code is MPL-2.0. Never copy third-party or copyleft code into the tree; `scripts/release-preflight` enforces SPDX/manifest hygiene.

## Common pitfalls

### macOS host (`crates/frostlight-mac/mac/`)
- **Never call `-[NSWorkspace iconForFile:]` or `-[NSImage initWithContentsOfURL:]` on third-party app bundles.** Both invoke `CFURLCopyResourcePropertyForKey` → `__getattrlist`, which triggers macOS Sandbox `kTCCServiceSystemPolicyAppBundles` approval upcalls. If `UserNotificationCenter` has another prompt open, `__getattrlist` stalls for 10s until the kernel watchdog expires and `frostlight --queries`'s `BUSY` watchdog kills the query host (breaking `catalog`, `targets`, and `frostlight-manager`). Load icons directly from `Info.plist` (`CFBundleIconFile`/`CFBundleIconName`) using POSIX `open`/`fstat`/`read` → `-[NSImage initWithData:]`.
- **Exact `CGSessionCopyCurrentDictionary()` key names:**
  - `kCGSessionLoginDoneKey` has **one** `S` (not `kCGSSessionLoginDoneKey`).
  - Session ID is `kCGSSessionAuditIDKey` / `kSCSecuritySessionID` (not `kCGSSessionIDKey`).
- **TCC dialogs and Spotlight during unlocked sessions:** `NSWorkspace.sharedWorkspace.frontmostApplication` can be a non-regular app (`UserNotificationCenter`, `Spotlight`, etc.) while the desktop is unlocked. Do not require `NSApplicationActivationPolicyRegular` to consider the console foregrounded, and treat `locked == null` (indeterminate, e.g. Secure Input active in a password field or terminal) as transient rather than locking/tearing down the unlock service.
- **macOS TCC & Gatekeeper alerts reject synthetic `CGEventPost` clicks.** WindowServer intentionally ignores third-party synthetic events on TCC consent prompts and Gatekeeper dialogs — that is a macOS security boundary, not a Frostlight bug. When `frostlight-unlock` is active, main-display Desktop mode automatically routes clicks and drags through `unlock-<id>.sock` → `frostlight-unlock`'s encrypted Apple Screen Sharing RFB control channel, which macOS accepts on TCC/Gatekeeper prompts (`FROSTLIGHT_UNLOCK_INPUT=0` disables it; `FROSTLIGHT_UNLOCK_POINTER_SCALE=2` halves coordinates for debugging).
- **Persistent virtual display (`com.bgub.beam.desktop`):** Avoid running a permanent `--desktop` virtual primary display on Macs with a physical monitor attached; it moves all windows and system TCC dialogs onto the invisible virtual primary display. Remote unlock already creates a HiDPI virtual display on demand and removes it on lock.
- **`NSScreen.screens` stays stale before `[NSApp run]`:** `startWindow()` runs before `[NSApp run]` pumps AppKit notifications, so newly created `CGVirtualDisplay`s (like `frostlight Stage` in `Windows.m`) will not appear in `NSScreen.screens` during startup. Use `CGDisplayIsOnline`/`CGDisplayIsActive`/`CGDisplayBounds` directly instead of spinning on `screenForDisplay()`.

### Remote unlock (`crates/frostlight-unlock` & `linux/frostlight-password`)
- **`screensharingd` ignores key events during display-change setup (~1.5s) and cold daemon cooldown (~1.7s):** After `channel::start()`, `screensharingd` blocks on its internal display-change semaphore and logs `ignore key event` until it sends its first encrypted server records (`displayInfo2`, vendor keysyms, keyboard language), and cold daemon starts can ignore key events for another ~1.7s after that. Always wait for the first `rx.receive()` (`server_ready`) before running the Shift input probe, return early from `unlock-probe` at ~220ms when zero Shift edges arrive, and keep retry coverage up to ~3.8s after `server_ready`.
- **Single-display guard during login vs. secondary window stages post-unlock:** Keep the strict sole-display check (`display_ready_for`) only during locked authentication before submitting the password. Once unlocked, individual app mirrors attach a secondary (non-primary) `3840×2560` `frostlight Stage` `CGVirtualDisplay`, so steady-state monitoring (`unlock_display_active`) and `ensure`/`stop` (`has_active_main_display`) must allow additional non-primary displays.
- **SSH multiplexing vs. RFB tunnel:** Reuse `frostlight_session::connection::client::path(machine, false)` (with fallback to `-S none` on SSH exit `255`) for short-lived `unlock-console` / `unlock-probe` / `unlock-finish` calls to avoid ~265ms per fresh handshake. Keep the long-lived RFB `-W 127.0.0.1:5900` tunnel on its own independent `-S none` SSH process so `frostlight-manager` reconnects never drop the unlock session.
- **GTK3 `gi` imports:** Always call `gi.require_version("Gdk", "3.0")`, `gi.require_version("GdkPixbuf", "2.0")`, and `gi.require_version("Gtk", "3.0")` *before* `from gi.repository import ...` so systems with GTK4/GDK4 installed do not fail with a version conflict.
- **Hyprland `hyprbars` & GTK3 corners:** Floating dialogs on Hyprland setups running `hyprbars` need `r["hyprbars:no_bar"] = true` (guarded on `hl.plugin and hl.plugin.hyprbars`) in their Lua window rule to avoid an extra titlebar. Avoid CSS `border-radius` on an opaque `Gtk.Window` (causes white corner artifacts); let Hyprland draw the outer border and rounding.
- **Don't swallow helper stderr:** Never redirect `frostlight-password` or `unlock_command` stderr to `/dev/null` — surface the first error line (or `journalctl --user -u <unit>` for systemd-run failures) so crashes and auth errors are visible to the user.

### Linux viewer (`crates/frostlight-linux`)
- **Cairo `arc()` inherits the current point:** `c.show_text(...)` leaves Cairo's current point at the end of the rendered string. Always call `c.new_path()` / `c.new_sub_path()` before drawing icons or arcs (e.g. `overlay.rs` `tooltip()` → `icon()`) to avoid stray connecting strokes across the canvas.
- **Single-process `frostlight --queries` serialization:** Any slow Mac-side query stalls `frostlight --bridge resident` and `frostlight-manager`'s per-Mac worker thread, causing `client::path()` to time out (450ms) and drop back to fresh SSH. Keep query handlers strictly bounded and non-blocking.
