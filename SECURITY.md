# Security of the source alpha

Use Frostlight only between trusted accounts on computers you control.
The viewer operates your real Mac login. A compromised viewer, an SSH key
holder with shell access or another process running as your user can have
much more access than the window on screen suggests.

## Before connecting

1. Limit macOS Remote Login to the intended account. Verify the SSH host
   fingerprint on the host Mac before accepting it on the client. Stop on a
   changed or unknown key. Check the destination and fingerprint independently.
2. Protect the client login, SSH configuration, agent and keys. Prefer a
   dedicated passphrase-protected key. A separate key helps revocation.
   By default it still grants shell access. Keep both systems, the SSH
   client and media libraries up to date.
3. Grant Screen & System Audio Recording only to the build you trust.
   Grant Accessibility only for control. Experimental visual privacy
   also needs local input observation. Test with a disposable document
   first. Avoid sensitive work on either device during the test.
4. Unlock the Mac locally. **The public alpha does not need your Mac
   password or Apple Screen Sharing.** Cancel any unexpected sign-in
   prompt. See [sign-in and lock behavior](PRIVACY.md#sign-in-and-lock).

## Trust boundaries

- **SSH.** Viewer traffic and queries run over OpenSSH. The client checks
  destinations and request words, uses batch mode and strict host-key
  checking, and disables agent, X11 and configured port forwarding.
  SSH configuration, proxy commands, executable search paths and the
  remote shell are still trusted. Never expose the bridge or its binary
  protocol through an unauthenticated listener. The peer supplies media,
  clipboard data, icons and other input to local parsers and native codecs.
- **Local processes.** The resident manager and Mac query and stream bridges
  use Unix sockets with private directories and same-user peer checks. When
  running, the resident manager can keep an authenticated SSH connection open
  and lend it to viewers. Treat its control sockets like the active SSH login.
  On Linux, the manager runs as an optional `systemd --user` service and the
  tray uses the session D-Bus. On macOS, Frostlight uses direct SSH by default
  and never spawns an unsupervised background daemon; the manager runs only if
  you start `frostlight manager serve` explicitly or install an opt-in
  `launchd` user agent (`com.bgub.frostlight.manager`). Run
  `frostlight manager stop` to close resident connections. These checks do not
  distinguish trusted programs from other programs running under the same
  account. Keep user directories, the runtime directory, service definitions,
  pinned `.app` bundles under `~/Applications/Frostlight Apps` (which wrap
  `~/.local/bin/frostlight` with validated bundle/machine IDs and ownership
  markers), and installed helpers private and writable only by trusted users.
- **Input.** Desktop control acts on the shared desktop. Window targeting
  checks process and window identity, geometry and focus where applicable.
  Focus can change between checking and delivering input. Menus, dialogs,
  keyboard shortcuts and drag operations can affect other windows.
  Avoid concurrent local input. Use `--view-only` to suppress remote input
  and transfers. Opening an app or creating a virtual display can still
  change the desktop. An SSH user can request a different session. On a client
  Mac, optional Accessibility permission enables a session `CGEventTap` only
  while the viewer window is active and fullscreen or shortcut capture is on,
  forwarding WindowServer-reserved Command shortcuts (`Cmd+Tab`, `Cmd+Space`,
  `Cmd+H`, `Cmd+M`, `Cmd+Q`, `Cmd+\``) while leaving `Ctrl+Shift` disconnect,
  fullscreen and mute shortcuts local. Without client Accessibility, the
  viewer still works and those shortcuts stay local.
- **Clipboard and files.** Transfers are enabled by default for interactive
  streams. Either endpoint can replace clipboard contents. A connected
  viewer trusts incoming clipboard messages without asking separately for
  each one. Verify the selection before pasting and treat received files
  as untrusted. Disable **Clipboard and files** or use `--no-clipboard`
  when unnecessary. See [storage and retention](PRIVACY.md#clipboard-and-files).
- **Physical access.** Anyone at an ordinary session can see or interfere
  with it. An experimental privacy curtain can disappear before the Mac
  locks. Treat an unconfirmed lock as an unlocked desktop.

## If you suspect exposure

Disconnect viewers, secure both computers and verify the Mac lock locally.
End any remaining SSH connections and independent screen shares. Revoking
a key prevents future authentication with that key but leaves established
sessions to be closed separately. Revoke affected keys and permissions,
rotate exposed credentials from a trusted device, and check clipboard
history, staged files, logs and notifications on both ends.

## Reporting a security issue

This alpha has no published private reporting address. Use a verified
private maintainer channel if one is available. Otherwise, request a
private channel without posting sensitive details. Include the revision,
OS versions, affected mode, expected and observed behavior and a minimal
example using synthetic data. Omit credentials, SSH configuration, network
identifiers, personal paths, screenshots, clipboard contents and raw logs.
