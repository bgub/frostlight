# Contributing to Frostlight

For bugs, give the revision, OS versions, compositor, build method, steps
and expected behavior. Remove hosts, window titles, clipboard contents and
credentials from reports. For vulnerabilities use the
[security reporting instructions](SECURITY.md#reporting-a-security-issue).

Keep changes focused. Include a regression test, update the relevant
guide and say which platforms you tested. Check both ends of a
[protocol change](docs/transport.md) and follow the
[native bridge checklist](tests/check-bridge.md) for ABI changes.
Format changed Rust with Cargo in its crate and native code with clang-format.
Review lockfile changes, [third-party origins](docs/licensing.md) and
[new source paths](docs/source.md).

## Check the source alpha

Start with a [verified export](docs/source.md) and the
[build dependencies](docs/install.md). From the export root, run

```sh
python3 -B -m unittest discover -s tests
tests/doctor
tests/check-bridge
```

On macOS, `./packaging/macos "$(mktemp -d)"` runs native and Rust tests,
builds an ad hoc app and verifies the extracted ZIP in isolation.

## Linux

Use a short temporary path for Unix sockets and the default target
directory for the release viewer. The manager suite uses fake SSH and
synthetic frames. For the Wayland reconnect test install Weston with the
headless backend and kiosk shell. Omit the Weston flag for offscreen only.

```sh
unset CARGO_TARGET_DIR
export TMPDIR=/tmp CARGO_BUILD_JOBS=2
export SDL_VIDEO_DRIVER=offscreen SDL_AUDIO_DRIVER=dummy
export SDL_RENDER_DRIVER=software FROSTLIGHT_DECODER=software
cargo test --locked -p frostlight-proto -p frostlight-session -p frostlight-linux
cargo clippy --locked --all-targets -p frostlight-proto -p frostlight-session -p frostlight-linux -- -D warnings
cargo build --release --locked -p frostlight-linux
FROSTLIGHT_TEST_WESTON=1 python3 -B tests/manager.py
```

On a non-root Linux account with Sway and Xwayland installed, also set
`FROSTLIGHT_TEST_SWAY=1` and `FROSTLIGHT_TEST_XWAYLAND=1` for the manager
suite. These add a headless Sway reconnect and verify SDL driver selection
with both a Wayland and an X display available.

Run `tests/tray` with PyGObject, Gio and `dbus-run-session`. Run
`tests/install-linux` for launcher tests, packaging, upgrades and removal
in a temporary home. [CI](.github/workflows/ci.yml) runs that larger build
on Ubuntu only. See [compatibility](docs/compatibility.md) for desktop
checks that need a real session.
