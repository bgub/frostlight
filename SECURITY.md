# Security of the source alpha

Use Frostlight only between trusted accounts on computers you control.
The viewer operates your real Mac login. A compromised viewer, an SSH key
holder with shell access or another process running as your user can have
much more access than the window on screen suggests.

## Before connecting

1. Limit macOS Remote Login to the intended account. Verify the SSH host
   fingerprint on the Mac before accepting it on Linux. Stop on a changed
   or unknown key. Check the destination and fingerprint independently.
2. Protect the Linux login, SSH configuration, agent and keys. Prefer a
   dedicated passphrase-protected key. A separate key helps revocation.
   By default it still grants shell access. Keep both systems, the SSH
   client and media libraries up to date.
3. Grant Screen & System Audio Recording only to the build you trust.
   Grant Accessibility only for control. Test with a disposable document
   first. Avoid sensitive work on either device during the test.
4. Unlock the Mac locally, or opt in to remote unlock via `frostlight unlock`
   using Apple Screen Sharing over SSH. Never enter your Mac password into an
   unexpected prompt.

## Trust boundaries

- **SSH.** OpenSSH authenticates both ends, carries queries and starts each stream. The client checks
  destinations and request words, uses batch mode and strict host-key
  checking, and disables agent, X11 and configured port forwarding.
  SSH configuration, proxy commands, executable search paths and the
  remote shell are still trusted. Never expose the bridge or its binary
  protocol through an unauthenticated listener. The peer supplies media,
  clipboard data, icons and other input to local parsers and native codecs.
- **QUIC.** Each Mac listener binds to the local address used by SSH.
  SSH delivers a fresh certificate fingerprint and a random 32-byte secret.
  The viewer checks the certificate before sending the secret over TLS.
  The Mac verifies the secret before forwarding media, clipboard or input.
  If UDP is unavailable, the stream uses SSH. Update both machines together.
  For SSH-only streaming, set `FROSTLIGHT_TRANSPORT=ssh` on Linux.
- **Local processes.** The Linux manager, Mac query and stream bridges, and
  optional remote-unlock pointer relay (`$XDG_RUNTIME_DIR/frostlight/unlock-<id>.sock`)
  use Unix sockets with private directories and same-user peer checks. The Linux
  manager can keep an authenticated SSH connection open and lend it to
  viewers. Treat its control sockets and any active unlock socket like the
  active SSH login. The tray uses the session D-Bus. These checks do not
  distinguish trusted programs from other programs running under the same
  account. Keep user directories, the runtime directory, service definitions
  and installed helpers private and writable only by trusted users.
- **Input.** Desktop control acts on the shared desktop. Window targeting
  checks process and window identity, geometry and focus where applicable.
  Focus can change between checking and delivering input. Menus, dialogs,
  keyboard shortcuts and drag operations can affect other windows. When
  `frostlight-unlock` is running, main-display desktop clicks and drags are
  delivered over Apple Screen Sharing's encrypted control channel, which can
  also interact with macOS TCC and Gatekeeper dialogs (set
  `FROSTLIGHT_UNLOCK_INPUT=0` to keep clicks on `CGEventPost` only). Avoid
  concurrent local input. Use `--view-only` to suppress remote input
  and transfers. Opening an app or creating a virtual display can still
  change the desktop. An SSH user can request a different session.
- **Clipboard and files.** Transfers are enabled by default for interactive
  streams. Either endpoint can replace clipboard contents. A connected
  viewer trusts incoming clipboard messages without asking separately for
  each one. Verify the selection before pasting and treat received files
  as untrusted. Disable **Clipboard and files** or use `--no-clipboard`
  when unnecessary.
- **Physical access.** Anyone at the Mac can see or interfere with the shared
  login session. Closing a viewer does not lock the Mac.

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
