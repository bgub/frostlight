use crate::clock::Tick;
use crate::settings::Machine;
mod apps;
mod audio;
mod clipboard;
mod codec;
mod controls;
mod display;
mod geometry;
mod keys;
mod metrics;
mod options;
mod outbound;
mod overlay;
mod picker;
mod stream;

use crate::protocol::{Command, Size};
use anyhow::{Result, ensure};
use controls::{Controls, Offline};
use display::{Display, Sdl};
use options::{Options, Target};
use overlay::Action;
use std::{
    env,
    io::BufReader,
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{self, Stdio},
    thread,
    time::{Duration, Instant},
};
use stream::{Sender, Stream};

fn launch(mut command: process::Command) -> Result<(UnixStream, process::Child)> {
    let (socket, child) = UnixStream::pair()?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    let ssh = command
        .stdin(Stdio::from(OwnedFd::from(child.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(child)))
        .spawn()?;
    Ok((socket, ssh))
}

fn ensure_hyprland_floating_rule() {
    if env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return;
    }
    let _ = process::Command::new("hyprctl")
        .args([
            "eval",
            r#"hl.window_rule({name="frostlight-floating",enabled=true,match={class="^frostlight-floating$"},float=true,center=true})"#,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn run() -> Result<()> {
    if env::args().skip(1).eq(["--test"]) {
        ensure!(keys::verify(), "Logical key mapping failed");
        codec::verify()?;
        println!("Logical key mapping OK");
        return Ok(());
    }
    let Some(mut o) = options::parse(env::args().skip(1))? else {
        return Ok(());
    };
    if o.floating {
        ensure_hyprland_floating_rule();
        Sdl::app_id("frostlight-floating");
    } else {
        Sdl::app_id(&o.target.app_id(&o.machine, o.legacy));
    }
    let sdl = Sdl::init(o.bench)?;
    if o.privacy() {
        require_private_host(&o.machine)?;
    }
    let mut display = None;
    let mut retries = 0;
    loop {
        let started = Instant::now();
        let result = session(&o.request(|| sdl.primary())?, &mut o, &mut display);
        let Err(ref error) = result else {
            return result;
        };
        let Some(cause) = error.downcast_ref::<std::io::Error>() else {
            return result;
        };
        if o.bench || o.privacy() || o.floating {
            return result;
        }
        if started.elapsed().as_secs() > 15 {
            retries = 0;
        }
        // Locked/asleep are valid replies from a reachable Mac. A dropped
        // transport is a hint to recheck the manager, never to repeat a launch.
        if cause.kind() != std::io::ErrorKind::NotConnected && retries == 0 {
            o.machine.connection_lost();
        }
        let Some(d) = display.as_mut() else {
            return result;
        };
        let delay = Duration::from_millis(400 << retries.min(4));
        retries += 1;
        eprintln!("Connection interrupted. Reconnecting ({retries})");
        d.keyboard_grab(false);
        let offer = stream::locked(error) && o.target.window().is_some() && o.sign_in().is_some();
        let notice = if offer {
            "Mac locked · Click to sign in"
        } else {
            stream::reconnect_notice(error)
        };
        d.title(
            &format!("{notice}   Ctrl+Shift+Esc to close"),
            &o.machine.host,
            !o.machine.settings.view_only,
        )?;
        d.reconnecting(notice)?;
        // Ignore clicks queued during SSH teardown, before this offer appeared.
        if controls::discard_pending() {
            return Ok(());
        }
        match controls::offline(delay, offer) {
            Offline::Close => return Ok(()),
            Offline::Retry => (),
            Offline::SignIn => {
                d.reconnecting("Sign in to resume")?;
                if sign_in_closed(&o)? {
                    return Ok(());
                }
                retries = 0;
            }
        }
    }
}

// Called only after an explicit gesture. Recheck the opt-in and keep
// handling close events during either managed or standalone sign-in.
fn sign_in_closed(o: &Options) -> Result<bool> {
    let Some(mut fallback) = o.sign_in() else {
        return Ok(false);
    };
    let machine = o.machine.clone();
    let ensure = thread::spawn(move || machine.managed_ensure(false));
    let poll = Duration::from_millis(50);
    while !ensure.is_finished() {
        if controls::disconnected(poll) {
            return Ok(true);
        }
    }
    if let Some(result) = ensure.join().unwrap() {
        if let Err(e) = result {
            eprintln!("Sign-in unavailable: {e}");
        }
        return Ok(false);
    }
    match fallback.spawn() {
        Ok(mut child) => {
            while child.try_wait()?.is_none() {
                if controls::disconnected(poll) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(true);
                }
            }
        }
        Err(e) => eprintln!("Could not start sign-in: {e}"),
    }
    Ok(false)
}

// Confirm protection support before a private request can launch an app.
fn require_private_host(machine: &Machine) -> Result<()> {
    let (socket, mut child) = launch(machine.ssh("capabilities")?)?;
    let mut reply = String::new();
    let result = crate::protocol::line(&mut BufReader::new(&socket), &mut reply);
    let _ = socket.shutdown(Shutdown::Both);
    if child.try_wait()?.is_none() {
        let _ = child.kill();
    }
    child.wait()?;
    ensure!(
        result.is_ok() && reply == crate::protocol::wire::CAPS,
        "This Mac cannot confirm private sessions. Update the host."
    );
    Ok(())
}
fn reap(mut ssh: process::Child) -> Result<()> {
    // Give SSH time to close the host session, but never hang the launcher.
    for _ in 0..50 {
        if ssh.try_wait()?.is_some() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = ssh.kill();
    ssh.wait()?;
    Ok(())
}

fn session(request: &str, o: &mut Options, display: &mut Option<Display>) -> Result<()> {
    let synthetic = request.starts_with("pattern ")
        && env::var("FROSTLIGHT_PATTERN_AUDIO").as_deref() == Ok("1")
        && env::var("SDL_AUDIO_DRIVER").as_deref() == Ok("dummy");
    let access = if o.machine.settings.view_only {
        "view"
    } else {
        "control"
    };
    let check_console = o.check_console && matches!(o.target, Target::Pinned(_));
    let reconnect = display.is_some();
    let (socket, ssh) = if o.quic() {
        let (ssh_sock, ssh) = launch(o.machine.stream_ssh(
            &format!("quic wire2 {access} {request}"),
            check_console,
            reconnect,
        )?)?;
        match crate::quic::connect(ssh_sock)? {
            crate::quic::ConnectOutcome::Quic(s) | crate::quic::ConnectOutcome::Fallback(s) => {
                (s, ssh)
            }
            crate::quic::ConnectOutcome::NonQuic(line, ssh_sock) if line.starts_with("FAIL2 ") => {
                let (viewer_sock, mut writer) = UnixStream::pair()?;
                let _ = std::io::Write::write_all(&mut writer, line.as_bytes());
                drop(writer);
                let _ = ssh_sock.shutdown(Shutdown::Both);
                (viewer_sock, ssh)
            }
            crate::quic::ConnectOutcome::NonQuic(_, ssh_sock) => {
                let _ = ssh_sock.shutdown(Shutdown::Both);
                let _ = reap(ssh);
                eprintln!("Mac host does not support QUIC, falling back to SSH");
                launch(o.machine.stream_ssh(
                    &format!("wire2 {access} {request}"),
                    check_console,
                    reconnect,
                )?)?
            }
        }
    } else {
        launch(o.machine.stream_ssh(
            &format!("wire2 {access} {request}"),
            check_console,
            reconnect,
        )?)?
    };
    let result = view(&socket, o, display, synthetic);
    let _ = socket.shutdown(Shutdown::Both);
    reap(ssh)?;
    result
}
fn view(
    socket: &UnixStream,
    o: &mut Options,
    slot: &mut Option<Display>,
    synthetic: bool,
) -> Result<()> {
    let started = Tick::now();
    let mut reader = BufReader::new(socket);
    if let Target::Pinned(bundle) = &o.target {
        stream::check_pinned(&mut reader)?;
        let Some(window) = apps::resolve(&o.machine, o.legacy, bundle, &mut reader)? else {
            process::Command::new(crate::settings::home().join(".local/bin/frostlight"))
                .args(o.launcher_args(bundle))
                .spawn()?;
            return Ok(());
        };
        // Reconnect to this exact window without launching the app again.
        o.target = Target::Window(window);
    }
    let private = o.privacy();
    let view_only = o.machine.settings.view_only;
    let greeting = thread::scope(|scope| -> Result<_> {
        if slot.is_none() {
            return stream::greeting(&mut reader, private, view_only).map(Some);
        }
        let task = scope.spawn(|| stream::greeting(&mut reader, private, view_only));
        let waiting = Instant::now();
        while !task.is_finished() {
            if controls::disconnected(Duration::from_millis(40)) {
                let _ = socket.shutdown(Shutdown::Both);
                return Ok(None);
            }
            if waiting.elapsed() >= Duration::from_secs(10) || Tick::now().resumed_since(started) {
                let _ = socket.shutdown(Shutdown::Both);
                return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into());
            }
        }
        Ok(Some(task.join().unwrap()?))
    })?;
    let Some((size, allowed)) = greeting else {
        return Ok(());
    };
    let settings = &o.machine.settings;
    let allowed = allowed && !settings.view_only;
    socket.set_read_timeout(None)?;
    if !allowed && !o.bench && !settings.view_only {
        eprintln!("View only. Enable Accessibility for frostlight.")
    }
    let tx = Sender::start(socket, o.transfers(allowed))?;
    let display = match slot {
        Some(d) => {
            d.resize(size)?;
            d
        }
        None => slot.insert(Display::new(
            size,
            allowed,
            settings.windowed,
            o.bench,
            o.floating,
            geometry::Geometry::for_app(o),
        )?),
    };
    let window = o.target.window();
    let mut title = window.map_or_else(|| "frostlight".to_owned(), |target| target.label());
    if private {
        title.push_str(" [Private]");
    }
    display.title(&title, &o.machine.host, allowed)?;
    if let Some(target) = window {
        display.icon(&target.icon);
    }

    let audio = if o.bench && !synthetic {
        None
    } else {
        audio::Audio::open(
            &o.machine.id,
            settings.muted && !synthetic,
            window.map(|t| t.pid),
        )
        .inspect_err(|e| eprintln!("Audio unavailable: {e}"))
        .ok()
    };
    let audio_available = audio.is_some();
    let muted = settings.muted || !audio_available;
    if muted && !o.bench {
        tx.send(Command::Mute(true))?;
    }
    let stream = Stream::new(audio);
    let mut controls = Controls::new(allowed, o, muted);
    let mut frames = Frames::default();
    let (result, stats) = thread::scope(|scope| {
        let worker = scope.spawn(|| stream.run(reader, &tx));
        let result = render(
            display,
            &mut controls,
            o,
            &stream,
            &tx,
            &mut frames,
            started,
        );
        let _ = socket.shutdown(Shutdown::Both);
        (result, worker.join().unwrap())
    });
    // A missing playback device is temporary. Retry the user’s chosen state on reconnect.
    if !o.bench && audio_available {
        o.machine.settings.muted = controls.bar.muted;
    }
    if let Some(start) = frames.start {
        let elapsed = start.elapsed().as_secs_f64();
        eprintln!(
            "{:.1} decoded fps, {:.1} presented fps, {:.1} Mbps",
            stats.decoded as f64 / elapsed,
            frames.count as f64 / elapsed,
            stats.bytes as f64 * 8e-6 / elapsed
        );
    }
    if o.bench {
        eprintln!("Cursor updates: {}", display.changes);
        eprintln!(
            "wire={} presented={} {}",
            crate::protocol::wire::CAPS,
            frames.count,
            stream.telemetry(&tx)
        );
    }
    result
}
#[derive(Default)]
struct Frames {
    count: u64,
    start: Option<Instant>,
}

// Wayland can leave the window at its creation size until the first buffer
// is committed. Never resize a Mac app to that provisional geometry.
struct Resize {
    requested: Size,
    waiting_for_frame: bool,
    pending: Option<Instant>,
}

impl Resize {
    fn new(size: Size, window: bool, now: Instant) -> Self {
        Self {
            requested: size,
            waiting_for_frame: window,
            pending: (!window).then_some(now),
        }
    }

    fn poll(
        &mut self,
        now: Instant,
        presented: bool,
        changed: bool,
        pixels: impl FnOnce() -> Size,
    ) -> Option<Size> {
        if self.waiting_for_frame {
            if !presented {
                return None;
            }
            self.waiting_for_frame = false;
            self.pending = Some(now);
        } else if changed {
            self.pending = Some(now);
        }
        if now.duration_since(self.pending?) < Duration::from_millis(180) {
            return None;
        }
        self.pending = None;
        let size = pixels().fit()?;
        if size == self.requested {
            return None;
        }
        self.requested = size;
        Some(size)
    }
}

fn render(
    d: &mut Display,
    c: &mut Controls,
    o: &Options,
    stream: &Stream,
    tx: &Sender,
    frames: &mut Frames,
    mut tick: Tick,
) -> Result<()> {
    let mut metrics = metrics::Metrics::new(&o.machine.id);
    let connected = Instant::now();
    let mut last = connected;
    let follows = o.follows() && (!c.bar.app || c.allowed);
    let mut resize = (follows || d.geometry.is_some())
        .then(|| Resize::new(d.size, o.target.window().is_some(), connected));
    let mut spawned: Vec<process::Child> = Vec::new();
    loop {
        spawned.retain_mut(|child| child.try_wait().ok().flatten().is_none());
        let timeout = if last.elapsed().as_millis() < 150 {
            8
        } else {
            100
        };
        let event = controls::wait_event(timeout);
        // On Linux Instant excludes suspended time. Discard pre-suspend
        // channels even when the SSH master hasn't yet noticed the roam.
        let next = Tick::now();
        if !o.bench && next.resumed_since(tick) {
            return Err(
                std::io::Error::new(std::io::ErrorKind::ConnectionReset, "Laptop resumed").into(),
            );
        }
        tick = next;
        let update = stream.take();
        if update.closed {
            return Ok(());
        }
        if let Some(e) = update.error {
            return Err(e.context("Stream ended unexpectedly"));
        }
        // No clicks, keys or transfers until a new frame has replaced the
        // reconnect UI. Check for suspend before dispatching the waking event.
        let mut change = if frames.start.is_none() {
            if event.is_some_and(controls::closes) {
                return Ok(());
            }
            controls::Change::default()
        } else {
            c.dispatch(d, tx, event)?
        };
        match change.action {
            Some(Action::Disconnect) => {
                if o.floating && c.allowed {
                    let _ = tx.send(Command::Close);
                    thread::sleep(Duration::from_millis(40));
                }
                return Ok(());
            }
            Some(Action::Mute) => {
                if let Some(muted) = stream.toggle_audio() {
                    c.bar.muted = muted;
                    tx.send(Command::Mute(muted))?;
                }
            }
            _ => {}
        }
        for child in update.children {
            match o.companion_command(&child).and_then(|mut cmd| {
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .map_err(Into::into)
            }) {
                Ok(proc) => spawned.push(proc),
                Err(e) => eprintln!("Could not open companion window {}: {e}", child.id),
            }
        }
        let now = Instant::now();
        if let Some(blocked) = update.blocked {
            change.repaint |= c.set_blocked(blocked);
        }
        d.update_cursor(update.cursor, c.local_cursor, o.machine.settings.cursor);
        let new_frame = update.frame.is_some();
        if let Some(frame) = update.frame {
            d.upload(frame, follows || o.target.window().is_some())?;
            frames.start.get_or_insert(now);
            frames.count += 1;
            last = now;
            change.repaint = true;
        }
        if change.repaint && frames.count > 0 {
            d.present((!o.bench).then_some((c.bar, c.keyboard, c.blocked)))?;
            if new_frame {
                if frames.count == 1 && controls::discard_pending() {
                    return Ok(());
                }
                if frames.count == 1 && !o.bench {
                    eprintln!(
                        "First frame presented after {} ms of viewer setup",
                        connected.elapsed().as_millis()
                    );
                }
                tx.presented(update.geometry);
            }
        }
        if let Some(resize) = &mut resize
            && let Some(size) =
                resize.poll(Instant::now(), frames.count > 0, change.resized, || {
                    d.remember_size();
                    d.pixels()
                })
            && follows
        {
            tx.send(Command::Resize(size))?;
        }
        if let Some(m) = &mut metrics {
            m.sample(frames.count, stream.bytes(), || stream.telemetry(tx));
        }
        match frames.start {
            None if connected.elapsed().as_secs() > 12 => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out waiting for first frame",
                )
                .into());
            }
            Some(t) if o.bench && t.elapsed().as_secs() >= 10 => {
                ensure!(
                    frames.count as f64 / t.elapsed().as_secs_f64() >= 30.,
                    "Below 30 fps"
                );
                return Ok(());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_waits_for_first_present_and_configure() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let original = Size(2850, 1778);
        let mut resize = Resize::new(original, true, start);
        let provisional = || panic!("sampled before the tiled size settled");
        assert_eq!(resize.poll(at(300), false, true, provisional), None);
        assert_eq!(resize.poll(at(520), false, false, provisional), None);
        assert_eq!(resize.poll(at(550), true, false, provisional), None);
        assert_eq!(resize.poll(at(630), true, true, provisional), None);
        assert_eq!(resize.poll(at(750), true, false, provisional), None);
        assert_eq!(resize.poll(at(810), true, false, || Size(2851, 1779)), None);

        // A later drag still follows the final size exactly once.
        assert_eq!(resize.poll(at(900), true, true, provisional), None);
        assert_eq!(resize.poll(at(1020), true, true, provisional), None);
        assert_eq!(
            resize.poll(at(1200), true, false, || Size(1601, 901)),
            Some(Size(1600, 900))
        );
        assert_eq!(resize.poll(at(1500), true, false, provisional), None);
    }

    #[test]
    fn mirror_without_configure_and_virtual_display_still_resize() {
        let start = Instant::now();
        let later = start + Duration::from_millis(180);
        let mut mirror = Resize::new(Size(1416, 1778), true, start);
        let pixels = || Size(2850, 1778);
        assert_eq!(mirror.poll(start, true, false, pixels), None);
        assert_eq!(mirror.poll(later, true, false, pixels), Some(pixels()));
        let mut desktop = Resize::new(Size(1280, 800), false, start);
        assert_eq!(desktop.poll(later, false, false, pixels), Some(pixels()));
    }
}
