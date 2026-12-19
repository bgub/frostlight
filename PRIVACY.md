# Privacy in the source alpha

Frostlight connects your Linux desktop or client Mac to the logged-in host Mac
over SSH. Anyone using that login can see or affect shared state. Start with a
non-sensitive app and check both displays. See [Security](SECURITY.md)
for permissions, trust assumptions and incident response.

## What crosses the connection

- Discovery can return app names, icons, bundle identifiers, window titles,
  process and window IDs, and permission status. A locked Mac can still
  reveal metadata. Launcher previews can include window contents before
  you open a stream. Disable previews to limit this. A private launch skips
  launcher previews but may still need the window list.
- Streams carry pixels, cursor information, audio and control messages.
  Audio is on by default. It can include other windows of the same app
  or system audio in desktop mode. `--mute` starts playback muted and asks
  the host to stop sending audio. Some samples can already be in flight,
  and macOS may still provide samples to the host. Other viewers and Mac
  speakers have independent audio.
- Interactive streams can send keys, clicks, pointer movement, resize
  requests and clipboard data. A virtual display shares the same login.
  Closing a viewer can leave apps open and their windows moved or resized.

## Local records

The launcher reads SSH aliases from the user's SSH configuration. Clients
keep machine destinations, settings and favorites under the XDG config
directory (`~/.config/frostlight/` by default). Pinned launchers and icons
persist under the XDG data directory on Linux, or as `.app` bundles under
`~/Applications/Frostlight Apps` on macOS. Ordinary app windows can save
geometry by machine and bundle under `frostlight/windows` in the XDG cache.
Private sessions skip that geometry cache. When running, the manager briefly
caches discovery results in memory and may remain connected after viewers
close (on macOS, it runs only when started explicitly or via an opt-in
`launchd` agent).

Stream counters live under `$XDG_RUNTIME_DIR/frostlight` on Linux (or the
user's private macOS temporary/cache runtime directory) and normally disappear
on exit. The viewer wrapper can write `frostlight.log` in the runtime directory
or `~/.cache`, and show errors in desktop notifications. The system journal,
macOS logs, shell history, window titles, desktop shortcuts, Spotlight indexing
of pinned `.app` bundles, and tray can disclose destinations, activity or
errors. Privacy mode does not erase these records. Check diagnostics locally
before sharing.

## Clipboard and files

With transfers enabled, a paste can read Wayland clipboard entries on Linux or
`NSPasteboard` entries on macOS (UTF-8 text, PNG/TIFF images or local regular
files). A drop can send files and paste into the active host Mac target. A copy
gesture briefly watches the host Mac pasteboard for changes (up to about
875 ms). Another app can write during that interval. Both macOS pasteboard
readers skip concealed, transient and auto-generated pasteboard types, but
sensitive contents can still cross. Dragging files out can also replace the
client clipboard. There is no continuous clipboard sync.

Transfers accept up to 64 regular files and 64 MiB per payload including
framing. Files are staged by basename in fresh directories. The client viewer
checks a 256 MiB spool budget under `<runtime-dir>/frostlight-transfers` and
sweeps marked batches at least an hour old on a later incoming file transfer.
Successful host Mac imports remain under `frostlight/` in the user's temporary
directory without a Frostlight expiry timer. Neither endpoint guarantees
deletion on disconnect. Save wanted files elsewhere. When done, review staged
copies and clipboard history on both devices. Other apps, clipboard managers
and OS sync can keep copies independently.

## Sign-in and lock

The public source export omits the experimental Apple sign-in helper.
It retains a Mac console-state header and diagnostic code. The core build
disables automatic sign-in. Never enter a Mac password into the alpha.
An older development service may already be sharing an unlocked console.
Installing the alpha or closing a viewer does not terminate that service.
End independent shares with their own controls and check the Mac in person.

An ordinary disconnect does not request a lock. Ordinary mirrors may
reconnect. If you need a locked desktop, lock it explicitly and confirm
the result. With experimental privacy enabled, startup rejects a positively
identified lock, but a missing or unrecognized lock flag can also pass
that check. Successful startup does not prove the lock state was known.

## Experimental visual privacy on macOS

Private streaming uses an **unlocked Mac login**. Physical displays get opaque
windows and a local escape notice. A listen-only event tap notices local input
and asks macOS to lock. The triggering event can reach the Mac. Frostlight
doesn't block local input, disable system controls or unlock the Mac.
Anything you type into a remote app still travels to the Mac.
Speakers, system dialogs and physical indicators can still reveal
activity. Use a separate protected environment when physical access is hostile.

### Ownership and startup

The streaming worker and the curtain owner are separate processes of the same
signed executable. The worker starts the helper with a local socket pair and a
shared copy of its exclusive lease. There is no helper network service. The
helper has no video, clipboard, SSH or remote input duties.

Ordinary interactive streams take shared leases. So do temporary display
sessions and app opens that could change the desktop. A private worker requires
an exclusive lease, held through helper teardown. A conflict returns an error
without terminating existing sessions. Pure view-only capture of an existing
target can coexist. This coordination applies to updated Frostlight processes
only. Older running workers and other Mac applications do not participate.

The helper checks its parent, display topology, the lock capability, input
observation and curtain coverage before acknowledging readiness. Only then may
a private request launch an app, move its window, focus it or start streaming.
A failed preflight leaves a closed app closed. If several windows already
exist the viewer may choose one before acquiring protection. If a cold launch
creates several windows, the worker cancels under protection and requests a
lock. It leaves the app running. Use private Desktop for that case.

### Failure handling

- Closing the control channel tells the helper to request lock independently of
  terminal packets. Abrupt worker death closes it too. The helper checks worker
  pulses every quarter second and ends a session after four seconds without one.
- The worker stops accepting new control if coverage pulses go stale for two
  seconds. On unexpected helper loss it makes a best-effort lock request.
  A helper crash can remove the curtains before lock takes effect.
- Negotiated private sessions allow 20 seconds for the first client ping and
  eight seconds between subsequent pings.
- Local activity, monitor loss, a new physical monitor, unsafe mirroring,
  loss of input observation and system sleep trigger teardown. Display
  reconfiguration can expose a frame before detection.
- A distributed lock notification only prompts a fresh session check.
  The helper records whether lock was requested and whether it was confirmed,
  failed or still unknown. After two seconds without confirmation it releases
  the curtains for local recovery. The desktop may still be unlocked.

The virtual display classes and AX window identifier lookup are weak imports.
Immediate lock and lock-state observation rely on undocumented macOS behavior.
Startup requires a callable lock function and an input observation tap.
Neither verifies that a future lock request will succeed. Ordinary captures
can continue read-only when the target's AX identity cannot be verified.

### Verification

The native build runs policy tests and a separate mock executable. The latter
uses unlinked test files, a socket pair and subprocesses. It never links the
real curtain or lock implementation. It exercises denied startup, helper loss,
abrupt worker death, lease conflicts and a stalled terminal writer.

Before relying on a new macOS version, arrange a supervised check with an
observer at the physical display and a disposable app. Verify first launch,
local escape, multi-window cancellation, monitor changes and disconnection.
Check the physical screen and lock state directly. A successful handshake or
a passing mock does not establish what a person saw.
