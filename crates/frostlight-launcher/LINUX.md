# frostlight on Linux

## Starting on Wayland

After configuring SSH and checking the Mac with `frostlight doctor HOST`,
save its trusted SSH destination in the Machines tab or from a terminal.

```sh
frostlight launcher --add-machine HOST
frostlight --machine HOST launcher
```

Replace `HOST` with an SSH alias, hostname or `user@host`. Adding a Mac
saves local settings only. It does not contact the host or change SSH trust.
The first Mac becomes the default. Use `--machine HOST` to select another.

`frostlight launcher` and plain `frostlight pick` use
`FROSTLIGHT_LAUNCHER=auto` by default. GPUI needs working Wayland and Vulkan
support. If GPUI fails during initialization or the first draw, Frostlight
tries the SDL viewer on the selected or default Mac. Wayland sessions with
`XDG_SESSION_TYPE=wayland` and no `WAYLAND_DISPLAY` use SDL directly on the
default socket. Once the palette opens,
a failure never triggers a second launch. A driver crash or hang may prevent
automatic fallback. Choose the backend explicitly in that case.

```sh
FROSTLIGHT_LAUNCHER=sdl frostlight launcher
FROSTLIGHT_LAUNCHER=gpui frostlight launcher --windows
```

The SDL picker searches existing windows on one Mac. Choose with a click or
Enter, or cancel with Esc. Use `frostlight desktop` for a desktop session.
App browsing, previews, settings and the Machines editor require GPUI.
An explicit `launcher BUNDLE` request in SDL mode uses `remote BUNDLE` and
may open the app on the Mac. The optional Hyprland floating rule is skipped
in explicit SDL mode. Other compositors need no control utility.

## Launch handoffs

The GPUI launcher and SDL viewer share `LaunchIntent` in
`crates/frostlight-session/src/connection.rs`. Machine-specific launches use a stable `id:` selector.
Pinned apps retain their desktop filenames, icons and Wayland IDs.

| Available windows | GPUI action for an app |
| --- | --- |
| None | Start the viewer with `remote BUNDLE`. Only the host mirror resolver may open the app. |
| One | Connect by window ID and owner PID. |
| Several | Filter the Windows tab by Mac and bundle and wait for a selection. |

The viewer hands a host `CHOOSE` response to `launcher --choose BUNDLE`.
Both backends filter by Mac and bundle and require a selection even when
only one window remains. If all matches disappear, GPUI offers Ctrl+R to
refresh or Esc for Apps. SDL reports that the windows closed and exits.
Neither backend reopens the app on a `CHOOSE` request.

## Controls and desktop integration

- **Smooth scrolling** accumulates fractional wheel motion on each axis so
  slow touchpad gestures can scroll or zoom in the mirrored app. Scrolling
  with different modifiers or leaving the window clears pending fractions.
- **App shortcuts** starts on **Standard**, forwarding SDL modifiers. When
  adding a new Mac on Hyprland with `/usr/share/omarchy/version` present, the
  launcher selects **Omarchy** to restore Command for compositor-remapped
  Super+A/C/X/V in mirrors. Physical Ctrl+C remains Control. The launcher
  saves this choice per Mac. Existing and imported settings keep explicit
  values, with Standard for a missing field. Choose Omarchy manually on
  older installations that use these remaps.
- **Focus on Mac**, the first button in the viewer toolbar, toggles shortcut
  capture for that viewer window. It is available in interactive app and desktop
  streams, but not in view-only streams. When enabled, the button is blue and
  the folded toolbar tab is tinted. Enabling it for an app window, or clicking
  it in fullscreen, also brings that window forward on the Mac. The recovery
  banner's **Bring forward** action only brings the Mac window forward.
- **Capture app shortcuts** sets the initial state for new windowed app mirrors
  and starts off. Windowed desktop streams start with capture off. Fullscreen
  always requests capture; leaving fullscreen restores the window's earlier
  choice. Changes apply only to that viewer window and persist across its
  reconnects. The toolbar change does not modify saved settings.
  Ctrl+Shift+Esc or Ctrl+Shift+F12 disconnects. A rejected request shows a
  five-second notice. Compositors can reserve individual shortcuts after success.
- The installer writes a hidden `frostlight-launcher.desktop` for the palette's
  Wayland app ID. Only `frostlight.desktop` appears in menus. Launching a viewer
  from the palette clears inherited activation tokens. GPUI 0.2.2 manages tokens
  for its own windows, URI and path actions. There is no fresh token handoff
  for a spawned viewer. Focus remains compositor-controlled.
- Concurrent launchers lock a sibling of `machines.json` before reloading
  settings. Independent preferences and favorites merge. Conflicting values
  or a stale machine list require reopening the launcher.

## Files and audio

File copies and the GTK drag shelf use `text/uri-list`. Sandboxed receivers
that require the FileTransfer portal may be unable to read those paths.
Staged batches live in `$XDG_RUNTIME_DIR/frostlight-transfers`. Publication
failure discards the staged files. The next incoming file transfer reclaims
owned batches at least an hour old. Without another transfer, files may remain
until runtime-directory cleanup. The shared staging budget is 256 MiB with
a minimum charge of 4 KiB per file. Save files promptly if they need to last.

`Audio::metrics()` reports cumulative missing and trimmed stereo frames for
one playback stream. Divide by 48 for milliseconds. Missing frames exclude
startup before the first packet and intentional mute. Trims count frames
removed by burst recovery. No audio content is recorded.

## Regression checks

Use an isolated HOME and XDG directories, offscreen SDL and dummy audio.
Run both locked Cargo test suites and `tests/install-linux`. Use a private
Wayland compositor for the ID and refused-grab checks. A compatible
host returning `CHOOSE` should see one mirror request and no automatic retry.
In the isolated compositor, set `VK_DRIVER_FILES` to a nonexistent file.
Check that automatic mode opens `frostlight-picker`, explicit GPUI fails
without an SSH request, and closing the picker starts no stream.
