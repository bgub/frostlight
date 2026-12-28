# Sessions, displays, and remote unlock

Frostlight streams windows or the full desktop from a real macOS login session
to Linux/Wayland. Understanding how macOS sessions, virtual displays, and
Frostlight's optional Apple Screen Sharing control channel fit together explains
both what Frostlight can do and where macOS draws hard security boundaries.

## Shared login session model

Unlike multi-user RDP or a separate headless X11 session, Frostlight attaches
directly to your Mac's active graphical login session:

- **ScreenCaptureKit** captures either the main display, an on-demand virtual
  display, or an individual application window (plus its owned popups and
  menus).
- **Accessibility and `CGEventPost`** deliver pointer movement, clicks, scroll
  events, and keyboard input into the active Mac session.
- **CoreAudio and Opus** stream either system audio (desktop mode) or
  process-scoped audio (single-window mirrors) at 48 kHz stereo.
- **Clipboard and file drops** sync between both machines unless disabled with
  `--no-clipboard` or **Settings → Clipboard and files**.

Because both computers share one macOS login, closing a Linux viewer disconnects
the stream without logging out or locking the Mac.

## Displays and window staging

Frostlight uses three display layouts depending on what you open:

| Mode | Command | Display used on Mac | Best for |
| --- | --- | --- | --- |
| Main desktop | `frostlight desktop` | Primary display (`--main`) | Full desktop, menu bar, system dialogs |
| Virtual desktop | `frostlight desktop --virtual` | On-demand `CGVirtualDisplay` | Matching a Linux window's aspect ratio |
| App / window mirror | `frostlight app NAME` or launcher | Secondary `frostlight Stage` (`3840×2560`, 2× HiDPI) | Seamless Wayland-tiled Mac apps |

### Why app mirrors use `frostlight Stage`

When a Mac has a small physical monitor attached (for example a `1920×1080`
display) or no monitor at all, macOS clamps window resize requests to the
display containing that window. If your Linux laptop has a higher-resolution
Retina screen, an app mirrored from a `1080p` Mac display could never grow to
fill your Wayland tile.

To solve this, individual app and window mirrors attach a secondary,
non-primary `3840×2560` (`1920×1280` logical at 2×) `CGVirtualDisplay` named
**frostlight Stage** and move the mirrored window onto it. The window can then
resize freely to match your Linux tile while your primary display stays
untouched.

### Companion windows and blocked input

Some Mac apps open detached secondary windows (for example, Quick Look
attachment previews in Messages or floating picture-in-picture windows).
Frostlight tracks newly opened windows from the same process:

- Detached floating or preview windows can automatically spawn a companion
  mirror on Linux so they don't disappear behind the main window.
- If another Mac window steals keyboard or pointer focus from an isolated
  window mirror, the viewer displays a local recovery banner (**Focus on Mac**,
  **Include window**, or **Dismiss**) instead of silently dropping input.

## The Apple Screen Sharing control channel

When a Mac is locked at the login screen, macOS blocks third-party
ScreenCaptureKit capture and rejects `CGEventPost` input. Frostlight's optional
`frostlight unlock` helper (`crates/frostlight-unlock`, clean-room MPL-2.0)
solves this by opening an encrypted control channel to macOS's built-in
**Screen Sharing** daemon (`screensharingd`) over SSH.

```text
Linux (frostlight-unlock)                        macOS (screensharingd)
  ├─ GTK3 password prompt (framed pipe)
  ├─ Independent SSH tunnel (-W 127.0.0.1:5900) ──► RFB 3.889 + Apple SRP-6a
  ├─ Virtual display request (0x1d, 2× HiDPI)  ──► Primary display sized to Linux
  ├─ Shift input probe + one-shot password     ──► Unlocks Mac login session
  └─ Peer-checked Unix socket (unlock-<id>.sock)
       ▲
       │ Desktop mode clicks & drags (RFB PointerEvent)
  Linux viewer (frostlight desktop)
```

### Step-by-step unlock flow

1. **Preflight over SSH:** `frostlight unlock ensure` queries the Mac's console
   state (`frostlight --bridge unlock-console`) over the multiplexed SSH master
   if available. If the Mac is already unlocked, it returns immediately without
   prompting.
2. **Password prompt & parallel tunnel warmup:** When locked, `systemd-run
   --user` starts a transient `frostlight-unlock-<machine-id>.service` unit.
   While `frostlight-password` (a small GTK 3 dialog) asks for your Mac login
   password, a background thread opens an independent `-S none` SSH tunnel
   (`-W 127.0.0.1:5900`) and completes the RFB `3.889` greeting so the channel
   is warm the moment you hit Enter. Your password is never written to disk and
   is zeroized right after delivery.
   If macOS closes the connection before authentication completes, for example
   while a previous Screen Sharing viewer is closing, the helper subscribes to
   macOS Screen Sharing lifecycle events and retries the connection. The RFB
   handshake determines readiness. There are at most four connection attempts,
   and the connection and authentication phase is limited to 30 seconds after
   the password is entered. The helper never retries within the same unlock
   after it has started sending the username or the SRP response. An explicit rejection is
   returned immediately. Callers can optionally set
   `FROSTLIGHT_UNLOCK_MARKER` to an absolute file path and
   `FROSTLIGHT_UNLOCK_ATTEMPT` to an identifier; the helper then records only
   explicit credential rejections in that file.
3. **Apple SRP-6a authentication:** `frostlight-unlock` authenticates to
   `screensharingd` using Apple's RFB security type `30` (RSA-wrapped username
   + RFC 3526 Group 16 4096-bit SRP-6a with PBKDF2-HMAC-SHA512) and unwraps the
   session's AES-128-CBC + chained SHA-1 MAC control channel keys.
4. **Dynamic HiDPI virtual display:** Immediately after auth, it sends an Apple
   virtual display descriptor (`0x1d`) matched to your Linux monitor's native
   pixel size (detected via `hyprctl monitors -j` or overridden with
   `FROSTLIGHT_UNLOCK_SIZE=WxH`, clamped and aligned for 2× HiDPI).
5. **Input readiness verification:** `screensharingd` ignores key events for
   ~1.5–3 seconds while bringing up the virtual display. `frostlight-unlock`
   waits for the first encrypted server record (`server_ready`), then sends
   Shift pulses and verifies live `CGEventSourceFlagsState` edges on the Mac
   via `unlock-probe` before transmitting the encrypted password burst **once**
   (never replayed).
6. **Steady-state monitoring:** Once unlocked, `systemd` receives `READY=1` and
   Frostlight connects normally. The helper keeps the
   Screen Sharing control channel alive until the Mac locks, the console
   session changes, the control channel closes, or you run `frostlight unlock stop`.
   macOS notifications trigger a fresh check of the console state, so no
   periodic status polling is needed. Before the unlock service exits, it closes
   the connection and waits for Screen Sharing to finish disconnecting (at most
   five seconds), allowing the next launch to connect immediately. Secondary displays
   (such as `frostlight Stage` for app mirrors) are allowed alongside the
   unlock virtual display.

## Clicking macOS TCC and Gatekeeper dialogs

macOS WindowServer intentionally ignores third-party synthetic `CGEventPost`
clicks on sensitive system prompts—including TCC privacy consent sheets
(*"would like to access files in your Documents folder"*), Gatekeeper alerts,
and `SecurityAgent` dialogs. That is a core macOS security boundary.

Because Apple's own `screensharingd` delivers pointer events through macOS's
trusted Screen Sharing input path, WindowServer **does** accept clicks sent over
the Screen Sharing control channel:

- While `frostlight-unlock` is running, it binds a private, same-user Unix
  socket (`0600`, `SO_PEERCRED` verified) at
  `$XDG_RUNTIME_DIR/frostlight/unlock-<machine-id>.sock`.
- In main-display Desktop mode (`frostlight desktop`), the Linux viewer lazily
  connects to that socket and routes **mouse clicks and active drags** through
  the encrypted Screen Sharing channel as RFB `PointerEvent` (type `5`)
  messages.
- **Hover cursor movement, cursor shapes, and scrolling** stay on Frostlight's
  low-latency QUIC channel so everyday motion stays smooth and responsive.
- Holding a mouse button across focus loss automatically sends a release event
  so buttons never get stuck, and disconnecting or stopping `frostlight-unlock`
  falls back seamlessly to normal `CGEventPost` input.

### Controls and debugging

- **Disable Screen Sharing click routing:** Run the viewer with
  `FROSTLIGHT_UNLOCK_INPUT=0` to keep all desktop clicks on `CGEventPost`.
- **Manual test click:** Run
  `frostlight unlock --machine <alias> click X Y [left|right|middle]` while
  unlocked to send a single click directly through the Screen Sharing channel.
- **Coordinate scaling override:** Set `FROSTLIGHT_UNLOCK_POINTER_SCALE=2`
  before unlocking if a macOS version expects logical points instead of backing
  pixels on HiDPI displays.

See the [Install guide](install.md#remote-unlock-optional) to enable Screen
Sharing and wire `unlock_command` into `machines.json`, and
[Security](../SECURITY.md) for the full trust model.
