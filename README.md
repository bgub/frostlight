# Frostlight

Open a Mac app from your Linux app menu. Its window runs on the Mac and
appears alongside your Wayland windows, with its own icon, audio and input.
You can also pick a specific window or stream the whole desktop.

**Source alpha.** Start with a Mac you control, awake and signed in, and a
Linux desktop that can reach it over SSH. Both computers share the Mac's
real session. Someone at the Mac can see your work, change focus or move the
pointer. Copy and paste can replace either clipboard.

[Docs](https://frostlight.bgub.dev) · [Install and uninstall](docs/install.md) ·
[Compatibility](docs/compatibility.md) · [Security](SECURITY.md)

## Install with an agent

No prebuilt binaries yet—the fastest way to set up both machines is to point
your coding agent at this repo:

> Clone `https://github.com/bgub/frostlight` and install Frostlight on my Mac
> and Linux machine following `README.md` and `docs/install.md`. Pause and
> tell me when I need to approve macOS Screen Recording, Accessibility,
> Remote Login, or verify the SSH host key fingerprint. Finish by running
> `frostlight doctor`.

## Try your first app

Use the same source revision on both computers. Run these commands from
the project root. For this walkthrough, leave the Mac unlocked with a blank
TextEdit document open.

### 1. Set up the Mac

Use macOS 15 or later, Xcode Command Line Tools, Rust and Cargo 1.99+,
Python 3 and Opus. With Homebrew installed, run

```sh
brew install opus
./build.sh
open -n ~/Applications/frostlight.app
```

The build tests and signs the app locally. No developer account is required.

1. In **frostlight Host**, allow **Screen & System Audio Recording**.
   Grant **Accessibility** if you want to control apps.
2. In **System Settings → General → Sharing**, enable **Remote Login**
   for your account only. This grants SSH shell access.
3. Note your username and hostname. Run `./scripts/dev/connect fingerprint` on
   the Mac and save the SSH fingerprint. Reopen Frostlight to recheck
   permissions, then close setup. Keep the Mac awake.

### 2. Install on Linux

Use a Wayland session and the [Linux build dependencies](docs/install.md#linux-wayland).
The app palette uses Vulkan. For a desktop without working Vulkan, use
the SDL window picker below. Install as your own user.

```sh
./install-linux
export PATH="$HOME/.local/bin:$PATH"
```

Keep that directory on your PATH in new terminals, too.

### 3. Check SSH

On Linux, use your existing SSH alias in place of `studio`. If you don't
have one, [set up an SSH key and alias](docs/install.md#verify-ssh-and-open-an-app).
Compare the full ED25519 fingerprint with the one from the Mac before
trusting the host. Stop on a mismatch.

Load the key into your desktop SSH agent. Run `frostlight doctor studio`
to check SSH access and Mac capture permissions.

### 4. Open TextEdit

**With the app palette**, run `frostlight launcher` and enter your alias
on first launch. In **Apps**, search for **TextEdit** and press **Enter**.
Select the window if prompted. Use **Ctrl+P** on an app in **Apps** to
add or remove its Linux menu shortcut.

**With the SDL picker**, save the Mac once if needed, then select the
open TextEdit window. Replace `studio` with your verified alias.

```sh
frostlight launcher --add-machine studio
FROSTLIGHT_LAUNCHER=sdl frostlight --machine studio launcher
```

Click inside the mirror to focus TextEdit. With Accessibility granted,
type a few words and watch them appear on the Mac. Resizing can resize
the actual Mac window. **Ctrl+Shift+Esc** disconnects and leaves the
app open.

## Everyday controls

| To do this | Use |
| --- | --- |
| Pick an existing window | **Windows** in the launcher or `frostlight pick` |
| See the menu bar, system dialogs or multiple apps | `frostlight desktop` |
| View without remote input, resize or clipboard | `frostlight desktop --view-only` |
| Toggle fullscreen or audio | **Ctrl+Shift+Enter** or **Ctrl+Shift+M** |
| Disconnect if your desktop reserves Escape | **Ctrl+Shift+F12** |
| Add another Mac or test its connection | **Machines** in the launcher |
| Target a saved Mac explicitly | `frostlight --machine studio list` |

Audio can include other windows of the same app, or the whole system in
desktop mode. Use `--mute` to start silently. **Settings → Clipboard and files**
controls transfers. Use `--no-clipboard` for a single session. File drops
paste into the active Mac target. Save received files before temporary
storage is reclaimed. See [Linux controls and file handling](crates/frostlight-launcher/LINUX.md).

Mirrors stream over SSH-bootstrapped QUIC by default (falling back to SSH if
UDP is blocked, or force SSH with `FROSTLIGHT_TRANSPORT=ssh`) and reconnect
after network interruptions. Closing the viewer doesn't lock the Mac.

### Remote unlock (optional)

To unlock a locked Mac remotely on demand—and click macOS TCC / Gatekeeper
dialogs from Linux desktop mode—enable **Screen Sharing** in macOS **System
Settings → General → Sharing** (for your account only), install GTK 3 +
PyGObject on Linux, and configure `unlock_command` for your machine in
`~/.config/frostlight/machines.json` (see [Remote unlock setup](docs/install.md#remote-unlock-optional)).
Use `frostlight unlock status` to check state and `frostlight unlock stop` to
lock the Mac again.

## If something goes wrong

- **SSH fails.** Check the hostname, Remote Login account and desktop SSH
  agent. Verify a changed host key directly on the Mac before trusting it.
- **Connected but no video or input.** Unlock the Mac. Reopen the host setup,
  recheck permissions and close setup. A rebuild with an ad hoc signature
  can require granting access again. Rerun `frostlight doctor studio`.
- **Launcher fails.** Run it from a Wayland terminal and try the SDL picker.
  Check [Linux compatibility](docs/compatibility.md) and the
  [connection manager](docs/manager.md) before filing a report.

## Learn more

- [Sessions, virtual displays & remote unlock](docs/sessions.md)
- [Tray](docs/tray.md) and [technical overview](ARCHITECTURE.md)
- [Contributing and tests](CONTRIBUTING.md) and [alpha source export](docs/source.md)

## License

Frostlight's original source is licensed under the
[Mozilla Public License 2.0](LICENSE). Third-party components retain their
own licenses. See the [licensing notes](docs/licensing.md) and
[third-party notices](THIRD_PARTY_NOTICES.md).
