# Linux connection manager

Open Frostlight and pick a saved Mac. The launcher and viewer use a running
manager when available. On systems with systemd user services, the installed
clients can start `frostlight-manager.service` on demand. Each Mac connects
on first use. Closing the launcher leaves managed connections ready.

**Without systemd**, ordinary launches and queries can use direct SSH.
To share connections, run `frostlight manager serve` in the foreground in
your desktop session. It needs a private `XDG_RUNTIME_DIR` owned by your user.
The manager tries to start the optional [tray](tray.md) when a graphical
display is available. Connections work without a tray, panel or session bus.

```sh
frostlight manager status --json
frostlight manager reconnect --machine 0123456789abcdef
frostlight manager reconnect
frostlight manager stop
FROSTLIGHT_MANAGER=0 frostlight launcher
```

Use an ID from the status output. Each machine has an `id`, SSH `host` and
connection `state`. Status and stop never start the manager. Both report an
error if it isn't running. Reconnect queues a fresh connection to the selected
Mac or all saved Macs. After changing an SSH alias, key or agent, reconnect to
apply the change.

| State | Meaning |
| --- | --- |
| idle | No connection requested, or an older host needs direct SSH |
| connecting | Opening SSH and verifying the resident bridge |
| connected | The bridge answered a ping on a verified connection |
| offline | Connection failed or was lost, retry pending |

**Stopping or reconnecting can interrupt viewers using that connection.**
An ordinary viewer can reconnect directly. Private launches, including their
capability checks, use independent connections. The next ordinary request can
start the service again. Set `FROSTLIGHT_MANAGER=0` to bypass it for a launch.
This leaves any existing manager running.

## Console state

A connected Mac can still be locked. Unlock it locally, or configure an
optional `unlock_command` array in `machines.json` to run an external unlock
hook when the host reports a locked screen. Reconnecting SSH and stopping the
manager never sign in or lock the Mac.

## Transport and metadata

- One foreground OpenSSH master per active Mac uses batch mode, strict host
  key checking and a fresh control socket inside a private runtime directory.
  A [resident bridge](resident-host.md) greeting and ping verify readiness.
  The manager checks the socket owner, type and inode before reuse. It sends
  a ping after ten quiet seconds, on a lost-stream hint or before handing
  out a connection last verified at least a second ago. A ping has three
  seconds to complete. Retry delays grow from one second to one minute.
  Timers include suspend time.
- The initial ordinary stream has its own SSH channel and FROST2 worker. It
  waits up to 450 ms for a control socket after local service startup.
  Service activation itself has a 500 ms budget. A missing
  manager, old host or unavailable connection falls back to direct SSH.
  Retries always use `-S none`. Frostlight never borrows an unrelated user
  ControlMaster. After updating an old Mac host, use reconnect to try again.
- Only catalog, targets and permission status replies are cached in memory.
  Catalog entries are fresh for one second, targets and status for half a
  second. Each of up to 16 managed Macs gets at most 8 MiB of cache. Larger
  replies up to 32 MiB pass through uncached. A stream launch, connection
  loss, sign-in check completion or changes to the machine invalidate its
  cache. Private requests bypass it. The manager stores no previews, media,
  inputs, clipboard contents or credentials.
- The local socket is `$XDG_RUNTIME_DIR/frostlight/manager.sock`. Both peers
  check the Linux UID. Machine requests must match the saved ID and host.
  The manager accepts no arbitrary SSH commands. A binary outside
  `~/.local/lib/frostlight` can use a running manager, but won't start the
  installed service.

## Checks

On Linux, run `cargo test --locked`. After building the release viewer,
run `python3 -B tests/manager.py` in the alpha export. It uses synthetic
metadata, an offscreen video frame and stand-ins for SSH and systemd. No
connection to a Mac is required.
