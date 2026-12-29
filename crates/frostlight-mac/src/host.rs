mod incoming;
mod output;
mod service;
use incoming::{Action, Incoming};
use output::{OUTPUT, Output};

use crate::protocol::{Command, Size, line};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    io::{self, BufReader},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    process,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn frostlightSetup();
    fn inputFocused() -> bool;
    fn frostlightPatternAudio();
    fn frostlightMirror(bundle: *const std::ffi::c_char, rate: i32, allowed: bool);
    fn frostlightWindow(id: u32, pid: i32, rate: i32, allowed: bool);
    fn focusWindow();
    fn admitBlockedWindow();
    fn closeWindow();
    fn frostlightDesktop(w: i32, h: i32) -> bool;
    fn frostlightPattern(w: i32, h: i32, rate: i32);
    fn frostlightStatus() -> u32;
    fn testInput() -> bool;
    fn frostlightUnlockConsole() -> i32;
    fn frostlightUnlockFinish(session_id: u64) -> i32;
    fn frostlightUnlockProbe(session_id: u64, display_id: u64) -> i32;
    fn frostlightStart(
        main: bool,
        bench: bool,
        w: i32,
        h: i32,
        rate: i32,
        audio: bool,
        allowed: bool,
    );
    fn beginCopy(drag: bool);
    fn exportDrag();
    fn importClipboard(data: *const u8, len: usize) -> bool;
    fn postInput(screen: u32, kind: u8, a: i32, b: i32, c: i32, m: i32) -> bool;
    fn acknowledgeFrame(ack_us: u64, decode_us: u64, queued_us: u64, bytes: u32);
    fn muteAudio(mute: bool);
    fn requestResize(width: i32, height: i32);
    fn frostlightExit(code: i32) -> !;
}

// LaunchServices must start the signed GUI process to retain the app's TCC identity.
fn launch(args: &[impl AsRef<std::ffi::OsStr>]) -> Result<()> {
    let app = env::current_exe()?
        .ancestors()
        .nth(3)
        .context("missing frostlight bundle")?
        .to_owned();
    ensure!(
        process::Command::new("/usr/bin/open")
            .arg("-gn")
            .arg(app)
            .arg("--args")
            .args(args)
            .status()?
            .success(),
        "could not start frostlight.app"
    );
    Ok(())
}

fn bridge(args: &[String]) -> Result<()> {
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["capabilities"] => {
            println!("{}", crate::protocol::wire::CAPS);
            return Ok(());
        }
        ["resident"] => return service::resident(),
        ["unlock-console"] => process::exit(unsafe { frostlightUnlockConsole() }),
        ["unlock-finish", sid] => {
            let sid: u64 = sid.parse().context("Invalid session ID")?;
            ensure!(sid > 0, "Invalid session ID");
            process::exit(unsafe { frostlightUnlockFinish(sid) });
        }
        ["unlock-probe", sid, did] => {
            let sid: u64 = sid.parse().context("Invalid session ID")?;
            let did: u64 = did.parse().context("Invalid display ID")?;
            ensure!(sid > 0 && did > 0, "Invalid unlock probe target");
            process::exit(unsafe { frostlightUnlockProbe(sid, did) });
        }
        _ => {}
    }
    if service::handles(args) {
        return service::bridge(args);
    }
    // Legacy viewers understand SSH fallback but cannot authenticate to QUIC.
    let stream_args = match args {
        [transport, rest @ ..] if transport == "quic2" => rest,
        [transport, rest @ ..] if transport == "quic" => {
            println!("QUIC_UNAVAILABLE");
            rest
        }
        _ => args,
    };
    ensure!(
        matches!(stream_args,[version, access, _, ..] if version == "wire2" && matches!(access.as_str(),"control"|"view")),
        "Update the viewer to use FROST2"
    );
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    service::private_dir(directory.path())?;
    let path = directory.path().join("frostlight");
    let server = UnixListener::bind(&path)?;
    server.set_nonblocking(true)?;
    let mut command = vec![path.as_os_str()];
    command.extend(stream_args.iter().map(std::ffi::OsStr::new));
    launch(&command)?;
    let start = Instant::now();
    let mut socket = loop {
        match server.accept() {
            Ok((s, _)) => {
                service::check_peer(&s)?;
                break s;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                ensure!(
                    start.elapsed() < Duration::from_secs(12),
                    "frostlight.app startup timed out"
                );
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    };
    drop(server);
    drop(directory);
    socket.set_nonblocking(false)?;
    if args.first().is_some_and(|a| a == "quic2") {
        match crate::quic::serve(socket)? {
            crate::quic::ServeOutcome::Done => return Ok(()),
            crate::quic::ServeOutcome::Fallback(s) => socket = s,
        }
    }
    let mut input = socket.try_clone()?;
    thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut input);
        let _ = input.shutdown(Shutdown::Write);
    });
    // Bypass stdout line buffering for binary frames.
    use std::os::fd::{AsFd, OwnedFd};
    let fd: OwnedFd = io::stdout().as_fd().try_clone_to_owned()?;
    if let Err(e) = io::copy(&mut socket, &mut std::fs::File::from(fd))
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(e.into());
    }
    Ok(())
}

// Streaming workers only. Reconnecting must not wait on a blocked video
// writer. Read shutdown wakes frostlightRead for its normal held-input reset.
static WIRE: OnceLock<UnixStream> = OnceLock::new();

#[unsafe(no_mangle)]
extern "C" fn frostlightReconnect() {
    if let Some(socket) = WIRE.get() {
        let _ = socket.shutdown(Shutdown::Read);
    }
}

fn send(data: &[u8]) {
    OUTPUT.get().unwrap().send(data);
}

unsafe fn raw_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

// The native caller owns its bytes only until this callback returns.
#[unsafe(no_mangle)]
unsafe extern "C" fn frostlightSend(ptr: *const u8, len: usize) {
    let bytes = unsafe { raw_bytes(ptr, len) };
    if !bytes.is_empty() {
        send(bytes);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn frostlightRecord(kind: u32, ptr: *const u8, len: usize) {
    OUTPUT
        .get()
        .unwrap()
        .record(kind.to_be_bytes(), unsafe { raw_bytes(ptr, len) });
}
#[unsafe(no_mangle)]
unsafe extern "C" fn frostlightMedia(
    ptr: *const u8,
    len: usize,
    time_us: u64,
    geometry: u64,
    audio: bool,
) {
    use crate::protocol::wire::*;
    let bytes = unsafe { raw_bytes(ptr, len) };
    if !bytes.is_empty() {
        OUTPUT.get().unwrap().enqueue(
            Header {
                kind: if audio { AUDIO } else { VIDEO },
                time_us,
                geometry,
                ..Default::default()
            },
            bytes,
        );
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn frostlightClipboard(ptr: *const u8, len: usize, drag: bool) {
    use crate::protocol::wire::*;
    let bytes = unsafe { raw_bytes(ptr, len) };
    if !bytes.is_empty() {
        OUTPUT.get().unwrap().enqueue(
            Header {
                kind: if drag { DRAG } else { CLIP },
                ..Default::default()
            },
            bytes,
        );
    }
}

// Window sessions may reject a press when focus changes. Only release
// keys and buttons that were actually delivered to that window.
#[derive(Default)]
struct Input {
    window: bool,
    held: std::collections::BTreeSet<i32>,
    buttons: [bool; 3],
}
impl Input {
    fn apply(&mut self, cmd: Command, mut emit: impl FnMut(u8, i32, i32, i32, i32) -> bool) {
        use Command::*;
        match cmd {
            Reset => {
                for key in std::mem::take(&mut self.held) {
                    emit(b'K', key, 0, 0, 0);
                }
                for (i, down) in self.buttons.iter_mut().enumerate() {
                    if std::mem::take(down) {
                        emit(b'B', i as i32, 0, 1, 0);
                    }
                }
            }
            Key(key, down, repeat, mods) => {
                if self.window && !down && !self.held.contains(&key) {
                    return;
                }
                if emit(b'K', key, down.into(), repeat.into(), mods) {
                    if down {
                        self.held.insert(key);
                    } else {
                        self.held.remove(&key);
                    }
                }
            }
            Button(button, down, clicks, mods) => {
                let pressed = &mut self.buttons[button as usize];
                if self.window && !down && !*pressed {
                    return;
                }
                if emit(b'B', button, down.into(), clicks, mods) {
                    *pressed = down;
                }
            }
            Wheel(x, y, m) => {
                emit(b'W', x, y, 0, m);
            }
            Move(x, y, m) => {
                emit(b'M', x, y, 0, m);
            }
            _ => {}
        }
    }
}
#[unsafe(no_mangle)]
extern "C" fn frostlightRead(screen: u32, allowed: bool) {
    let mut reader = BufReader::new(WIRE.get().unwrap());
    let mut input = Input {
        window: screen == 0,
        ..Input::default()
    };
    let emit = |kind, a, b, c, m| unsafe { postInput(screen, kind, a, b, c, m) };
    let mut clipboard = false;
    let mut buf = String::new();
    let out = OUTPUT.get().unwrap();
    let allowed = allowed && !out.view;
    let mut incoming = Incoming::default();
    while line(&mut reader, &mut buf).is_ok() {
        let action = match incoming.parse(out, &buf, &mut reader, clipboard) {
            Ok(action) => action,
            Err(_) => break,
        };
        match action {
            Action::Continue => continue,
            Action::Paste(data) => {
                if allowed
                    && unsafe {
                        inputFocused()
                            && importClipboard(data.as_ptr(), data.len())
                            && inputFocused()
                    }
                {
                    for down in [true, false] {
                        input.apply(Command::Key(9, down, false, crate::protocol::COMMAND), emit);
                    }
                } else {
                    out.record(crate::protocol::wire::NAK, &[]);
                }
            }
            Action::Command(cmd) => match cmd {
                Command::Clipboard if allowed => clipboard = true,
                Command::DragOut if clipboard && input.buttons[0] && allowed => unsafe {
                    exportDrag()
                },
                Command::Key(8 | 7, true, false, crate::protocol::COMMAND)
                    if clipboard && allowed =>
                {
                    unsafe { beginCopy(false) };
                    input.apply(cmd, emit);
                }
                Command::Button(0, true, _, _) if clipboard && allowed => {
                    unsafe { beginCopy(true) };
                    input.apply(cmd, emit);
                }
                Command::Focus if allowed => unsafe { focusWindow() },
                Command::Group if allowed => unsafe { admitBlockedWindow() },
                Command::Close if allowed => unsafe { closeWindow() },
                Command::Mute(b) => unsafe { muteAudio(b) },
                Command::Resize(Size(w, h)) if !out.view => unsafe { requestResize(w, h) },
                _ if allowed => input.apply(cmd, emit),
                _ => {}
            },
        }
    }
    input.apply(Command::Reset, emit);
    unsafe { frostlightExit(0) }
}

fn window_ids(id: &str, pid: &str) -> Result<(u32, i32)> {
    let ids = (id.parse()?, pid.parse()?);
    ensure!(ids.0 > 0 && ids.1 > 0, "Invalid window target");
    Ok(ids)
}

fn bitrate(raw: &str) -> Result<i32> {
    let rate = raw.parse()?;
    ensure!((1..=100).contains(&rate), "Invalid bitrate");
    Ok(rate)
}

fn dimensions(w: &str, h: &str, error: &str) -> Result<Size> {
    let size = Size(w.parse()?, h.parse()?);
    ensure!(size.valid(), "{error}");
    Ok(size)
}

fn parse_desktop_options(mode: &str, extras: &[&str]) -> Result<(bool, bool)> {
    ensure!(
        matches!(mode, "main" | "bench" | "virtual"),
        "Unknown display mode"
    );
    match extras {
        ["cursor2"] => Ok((false, false)),
        ["cursor2", sound @ ("audio" | "muted")] => Ok((true, *sound == "muted")),
        _ => bail!("Invalid stream options"),
    }
}

fn session(args: &[String]) -> Result<()> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    // Synthetic frames never need capture or input permission preflight.
    if let ["pattern", w, h, rate] = args.as_slice() {
        let Size(w, h) = dimensions(w, h, "Unsupported dimensions or bitrate")?;
        let rate = bitrate(rate)?;
        if env::var("FROSTLIGHT_PATTERN_AUDIO").as_deref() == Ok("1") {
            unsafe { frostlightPatternAudio() };
        }
        unsafe { frostlightPattern(w, h, rate) };
        return Ok(());
    }
    let status = unsafe { frostlightStatus() };
    let out = OUTPUT.get().unwrap();
    let allowed = status & 2 != 0 && !out.view;
    match args.as_slice() {
        _ if status & 1 == 0 => bail!("Enable Screen Recording for frostlight"),
        ["mirror", bid, rate] => {
            let bundle = std::ffi::CString::new(*bid)?;
            unsafe { frostlightMirror(bundle.as_ptr(), bitrate(rate)?, allowed) };
        }
        ["window", id, pid, rate] => {
            let (id, pid) = window_ids(id, pid)?;
            unsafe { frostlightWindow(id, pid, bitrate(rate)?, allowed) };
        }
        [mode, w, h, rate, extras @ ..] => {
            let size = dimensions(w, h, "Unsupported dimensions or bitrate")?;
            return desktop(mode, size, bitrate(rate)?, extras, allowed);
        }
        _ => bail!("Expected mode width height Mbps"),
    }
    Ok(())
}

fn desktop(mode: &str, Size(w, h): Size, rate: i32, extras: &[&str], allowed: bool) -> Result<()> {
    let (audio, muted) = parse_desktop_options(mode, extras)?;
    unsafe {
        muteAudio(muted);
        frostlightStart(
            mode == "main",
            mode == "bench",
            w,
            h,
            rate,
            audio,
            allowed,
        )
    }
    Ok(())
}
pub fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.as_slice() {
        [] => {
            unsafe { frostlightSetup() };
            // A running process may still see the previous macOS privacy grant.
            let _ = service::retire();
            Ok(())
        }
        [command] if command == "--queries" => service::run(),
        [command, w, h] if command == "--desktop" => {
            let Size(w, h) = dimensions(w, h, "Invalid desktop size")?;
            ensure!(
                unsafe { frostlightDesktop(w, h) },
                "Could not keep frostlight desktop active"
            );
            Ok(())
        }
        [command, rest @ ..] if command == "--bridge" => bridge(rest),
        [path, version, access, rest @ ..] if version == "wire2" => {
            let socket = UnixStream::connect(path)?;
            service::check_peer(&socket)?;
            WIRE.set(socket).unwrap();
            ensure!(matches!(access.as_str(), "control" | "view"));
            let view = access == "view";
            Output::start(view)?;
            session(rest).inspect_err(|e| send(format!("ERROR {e}\n").as_bytes()))
        }
        _ => bail!("Expected a FROST2 worker request"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[test]
    fn reconnect_wakes_reader() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        WIRE.set(stream).unwrap();
        let reader = thread::spawn(|| {
            let mut socket = WIRE.get().unwrap();
            socket.read(&mut [0]).unwrap()
        });

        frostlightReconnect();
        assert_eq!(reader.join().unwrap(), 0);
    }

    #[test]
    fn capture_arguments() {
        assert_eq!(window_ids("17", "34").unwrap(), (17, 34));
        for (id, pid) in [("0", "1"), ("1", "-1"), ("1", "0"), ("4294967296", "1")] {
            assert!(window_ids(id, pid).is_err());
        }
        for (raw, valid) in [("0", false), ("1", true), ("100", true), ("101", false)] {
            assert_eq!(bitrate(raw).is_ok(), valid);
        }
    }

    #[test]
    fn validated_dimensions() {
        assert_eq!(dimensions("640", "400", "invalid").unwrap(), Size(640, 400));
        for (w, h) in [
            ("639", "400"),
            ("640", "401"),
            ("4098", "400"),
            ("x", "400"),
        ] {
            assert!(dimensions(w, h, "invalid").is_err());
        }
    }

    #[test]
    fn rejected_presses_have_no_releases() {
        let mut input = Input {
            window: true,
            ..Input::default()
        };
        for down in [true, false] {
            for cmd in [
                Command::Key(17, down, false, 0),
                Command::Button(1, down, 1, 0),
            ] {
                input.apply(cmd, |_, _, state, _, _| {
                    assert_eq!(state, 1);
                    false
                });
            }
        }
        input.apply(Command::Reset, |_, _, _, _, _| {
            panic!("nothing was pressed")
        });
    }
    #[test]
    fn desktop_option_parsing() {
        assert_eq!(
            parse_desktop_options("main", &["cursor2", "audio"]).unwrap(),
            (true, false)
        );
        assert_eq!(
            parse_desktop_options("virtual", &["cursor2", "muted"]).unwrap(),
            (true, true)
        );
        assert_eq!(
            parse_desktop_options("bench", &["cursor2"]).unwrap(),
            (false, false)
        );
        for (mode, extras) in [
            ("main", &["cursor"][..]),
            ("main", &["cursor2", "audio", "extra"][..]),
            ("other", &["cursor2"][..]),
        ] {
            assert!(parse_desktop_options(mode, extras).is_err());
        }
    }

    #[test]
    fn release_once() {
        let mut input = Input::default();
        let mut events = Vec::new();
        for cmd in [
            Command::Key(55, true, false, 8),
            Command::Button(0, true, 1, 0),
            Command::Reset,
            Command::Reset,
        ] {
            input.apply(cmd, |kind, k, d, _, _| {
                events.push((kind, k, d));
                true
            });
        }
        assert_eq!(
            events,
            [(b'K', 55, 1), (b'B', 0, 1), (b'K', 55, 0), (b'B', 0, 0)]
        );
    }
}
