use crate::{auth, channel, password, probe, tunnel::Tunnel};
use anyhow::{Context, Result, bail, ensure};
use frostlight_session::connection::client;
use frostlight_session::settings::{Machine, cache};
use serde::Deserialize;
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);
const STARTUP_POLL_DELAY: Duration = Duration::from_millis(40);
const STOP_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_LOCK_POLL: Duration = Duration::from_millis(250);
const MAX_POINTER_CLIENTS: usize = 8;
const MAX_POINTER_LINE: usize = 128;

pub fn unit_name(machine: &Machine) -> String {
    format!("frostlight-unlock-{}.service", machine.id)
}

pub fn input_socket_path(machine: &Machine) -> Result<PathBuf> {
    ensure!(!machine.id.is_empty(), "Missing machine ID");
    Ok(client::directory()?.join(format!("unlock-{}.sock", machine.id)))
}

fn pointer_size(target_size: (u32, u32)) -> (u32, u32) {
    if env::var("FROSTLIGHT_UNLOCK_POINTER_SCALE").as_deref() == Ok("2") {
        ((target_size.0 / 2).max(1), (target_size.1 / 2).max(1))
    } else {
        target_size
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PointerCommand {
    Pointer { mask: u8, x: u16, y: u16 },
    Click { mask: u8, x: u16, y: u16 },
}

impl PointerCommand {
    fn parse(line: &str, size: (u32, u32)) -> Result<Self> {
        let mut parts = line.split_whitespace();
        let op = parts.next().context("empty pointer command")?;
        let mask: u8 = parts.next().context("missing button mask")?.parse()?;
        let x: u16 = parts.next().context("missing x coordinate")?.parse()?;
        let y: u16 = parts.next().context("missing y coordinate")?.parse()?;
        ensure!(parts.next().is_none(), "unexpected trailing arguments");
        ensure!(mask <= 7, "invalid button mask {mask}");
        let clamp = |v: u16, dim: u32| v.min(dim.saturating_sub(1).min(u32::from(u16::MAX)) as u16);
        match op {
            "P" => {
                let (px, py) = channel::normalized_to_pointer(x, y, size);
                Ok(Self::Pointer { mask, x: px, y: py })
            }
            "C" => {
                ensure!(mask != 0, "click requires non-zero button mask");
                let (px, py) = channel::normalized_to_pointer(x, y, size);
                Ok(Self::Click { mask, x: px, y: py })
            }
            "X" => Ok(Self::Pointer {
                mask,
                x: clamp(x, size.0),
                y: clamp(y, size.1),
            }),
            "XC" => {
                ensure!(mask != 0, "click requires non-zero button mask");
                Ok(Self::Click {
                    mask,
                    x: clamp(x, size.0),
                    y: clamp(y, size.1),
                })
            }
            _ => bail!("unknown pointer command {op}"),
        }
    }

    fn wants_reply(&self) -> bool {
        matches!(self, Self::Click { .. })
    }
}

struct PointerClient {
    stream: UnixStream,
    buf: Vec<u8>,
}

fn bind_pointer_listener(path: PathBuf) -> Result<(PathBuf, UnixListener)> {
    if let Some(parent) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .with_context(|| format!("creating socket directory {}", parent.display()))?;
        client::private_dir(parent)?;
    }
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("removing stale {}", path.display())),
    }
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("binding unlock pointer socket {}", path.display()))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("setting permissions on {}", path.display()))?;
    listener
        .set_nonblocking(true)
        .context("setting unlock pointer socket nonblocking")?;
    Ok((path, listener))
}

struct PointerServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl PointerServer {
    fn spawn<W: Write + Send + 'static>(
        path: PathBuf,
        listener: UnixListener,
        mut tx: channel::Tx,
        mut writer: W,
        coord_size: (u32, u32),
        reader_alive: Arc<AtomicBool>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let worker = thread::spawn(move || {
            let mut clients: Vec<PointerClient> = Vec::new();
            let mut fds: Vec<libc::pollfd> = Vec::new();
            let mut tmp = [0u8; 256];

            while !stop_flag.load(Ordering::SeqCst) && reader_alive.load(Ordering::SeqCst) {
                fds.clear();
                fds.push(libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                for c in &clients {
                    fds.push(libc::pollfd {
                        fd: c.stream.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    });
                }

                // SAFETY: fds points to a valid slice of pollfd structs for the call duration.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 200) };
                if ready <= 0 {
                    continue;
                }

                let mut accepted = Vec::new();
                if fds[0].revents & libc::POLLIN != 0 {
                    while let Ok((stream, _)) = listener.accept() {
                        if client::check_peer(&stream).is_err()
                            || stream.set_nonblocking(true).is_err()
                        {
                            continue;
                        }
                        accepted.push(PointerClient {
                            stream,
                            buf: Vec::new(),
                        });
                    }
                }

                let mut channel_dead = false;
                let mut idx = 0;
                let mut fd_idx = 1;
                while idx < clients.len() {
                    let revents = fds.get(fd_idx).map_or(0, |p| p.revents);
                    fd_idx += 1;
                    if revents == 0 {
                        idx += 1;
                        continue;
                    }
                    if revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                        clients.remove(idx);
                        continue;
                    }
                    let mut keep = true;
                    loop {
                        match clients[idx].stream.read(&mut tmp) {
                            Ok(0) => {
                                keep = false;
                                break;
                            }
                            Ok(n) => {
                                clients[idx].buf.extend_from_slice(&tmp[..n]);
                                while let Some(nl) =
                                    clients[idx].buf.iter().position(|&b| b == b'\n')
                                {
                                    let raw: Vec<u8> = clients[idx].buf.drain(..=nl).collect();
                                    if raw.len() > MAX_POINTER_LINE {
                                        keep = false;
                                        break;
                                    }
                                    let line = match std::str::from_utf8(&raw) {
                                        Ok(s) => s.trim(),
                                        Err(_) => {
                                            keep = false;
                                            break;
                                        }
                                    };
                                    if line.is_empty() {
                                        continue;
                                    }
                                    match PointerCommand::parse(line, coord_size) {
                                        Ok(cmd) => {
                                            let wants_reply = cmd.wants_reply();
                                            let res = match cmd {
                                                PointerCommand::Pointer { mask, x, y } => {
                                                    tx.pointer(&mut writer, mask, x, y)
                                                }
                                                PointerCommand::Click { mask, x, y } => {
                                                    tx.click(&mut writer, mask, x, y)
                                                }
                                            };
                                            match res {
                                                Ok(()) => {
                                                    if wants_reply {
                                                        let _ =
                                                            clients[idx].stream.write_all(b"OK\n");
                                                    }
                                                }
                                                Err(e) => {
                                                    if wants_reply {
                                                        let _ = writeln!(
                                                            clients[idx].stream,
                                                            "ERR {e}"
                                                        );
                                                    }
                                                    reader_alive.store(false, Ordering::SeqCst);
                                                    channel_dead = true;
                                                    break;
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = writeln!(clients[idx].stream, "ERR {e}");
                                        }
                                    }
                                }
                                if channel_dead
                                    || !keep
                                    || clients[idx].buf.len() > MAX_POINTER_LINE
                                {
                                    keep = false;
                                    break;
                                }
                            }
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                keep = false;
                                break;
                            }
                        }
                    }
                    if channel_dead {
                        break;
                    }
                    if keep {
                        idx += 1;
                    } else {
                        clients.remove(idx);
                    }
                }
                if channel_dead {
                    break;
                }
                for client in accepted {
                    if clients.len() >= MAX_POINTER_CLIENTS {
                        clients.remove(0);
                    }
                    clients.push(client);
                }
            }
        });
        Self {
            path,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for PointerServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

#[allow(dead_code)]
enum ChannelGuard<W> {
    Server(PointerServer),
    Idle(W),
}

pub fn click(machine: &Machine, x: u16, y: u16, button_mask: u8) -> Result<()> {
    ensure!(
        (1..=7).contains(&button_mask),
        "invalid button mask {button_mask}"
    );
    let path = input_socket_path(machine)?;
    send_click_to_socket(&path, x, y, button_mask)
}

fn send_click_to_socket(path: &Path, x: u16, y: u16, button_mask: u8) -> Result<()> {
    client::socket_file(path)
        .with_context(|| format!("Unlock input socket unavailable ({})", path.display()))?;
    let mut stream = UnixStream::connect(path)
        .with_context(|| format!("connecting to unlock input socket {}", path.display()))?;
    client::check_peer(&stream)?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "XC {button_mask} {x} {y}")?;
    stream.flush()?;
    let mut line = String::new();
    let n = BufReader::new(&stream).read_line(&mut line)?;
    ensure!(n > 0, "Unlock service closed input socket");
    let reply = line.trim();
    if reply == "OK" {
        return Ok(());
    }
    if let Some(err) = reply.strip_prefix("ERR ") {
        bail!("{err}");
    }
    bail!("Unexpected reply from unlock service: {reply}")
}

fn lock_path(machine: &Machine) -> PathBuf {
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(cache);
    base.join("frostlight")
        .join(format!("unlock-{}.lock", machine.id))
}

fn acquire_lock(machine: &Machine) -> Result<File> {
    let path = lock_path(machine);
    if let Some(parent) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .with_context(|| format!("creating lock directory {}", parent.display()))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("opening lockfile {}", path.display()))?;
    file.lock()
        .with_context(|| format!("locking {}", path.display()))?;
    Ok(file)
}

fn unit_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn unit_deactivating(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "show", "--property=ActiveState", "--value", unit])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.trim_ascii() == b"deactivating")
}

fn unit_gone(show: &str) -> bool {
    let mut load = None;
    let mut active = None;
    let mut pid = None;
    for line in show.lines() {
        if let Some(v) = line.strip_prefix("LoadState=") {
            load = Some(v);
        } else if let Some(v) = line.strip_prefix("ActiveState=") {
            active = Some(v);
        } else if let Some(v) = line.strip_prefix("MainPID=") {
            pid = Some(v);
        }
    }
    load == Some("not-found") && active == Some("inactive") && pid == Some("0")
}

/// Stop the previous unlock service. A transient unit with --collect can
/// finish and disappear between observing it and stopping it.
fn stop_previous_unit(unit: &str) -> Result<()> {
    let stopped = Command::new("systemctl")
        .args(["--user", "stop", unit])
        .stdin(Stdio::null())
        .status()
        .context("stopping the previous unlock service")?;
    if stopped.success() {
        return Ok(());
    }
    let state = Command::new("systemctl")
        .args([
            "--user",
            "show",
            "--property=LoadState",
            "--property=ActiveState",
            "--property=MainPID",
            unit,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .context("checking the previous unlock service")?;
    ensure!(
        state.status.success() && unit_gone(&String::from_utf8_lossy(&state.stdout)),
        "Could not stop the previous unlock service"
    );
    Ok(())
}

fn notify_ready() -> Result<()> {
    let Some(raw) = env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    if raw.is_empty() {
        return Ok(());
    }
    let sock = UnixDatagram::unbound().context("creating NOTIFY_SOCKET datagram")?;
    let bytes = raw.as_encoded_bytes();
    #[cfg(target_os = "linux")]
    if let Some(abstract_name) = bytes.strip_prefix(b"@") {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::SocketAddr;
        let addr = SocketAddr::from_abstract_name(abstract_name)
            .context("invalid abstract NOTIFY_SOCKET")?;
        sock.send_to_addr(b"READY=1", &addr)
            .context("sending READY=1 to abstract NOTIFY_SOCKET")?;
        return Ok(());
    }
    let _ = bytes;
    sock.send_to(b"READY=1", PathBuf::from(raw))
        .context("sending READY=1 to NOTIFY_SOCKET")?;
    Ok(())
}

#[derive(Deserialize)]
struct HyprMonitor {
    width: u32,
    height: u32,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    transform: u8,
}

fn parse_size_env(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.trim().split_once(['x', 'X'])?;
    Some(channel::normalize_display_size(
        w.parse().ok()?,
        h.parse().ok()?,
    ))
}

fn hyprland_display_size() -> Option<(u32, u32)> {
    let mut child = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => {
                let output = child.wait_with_output().ok()?;
                let monitors: Vec<HyprMonitor> = serde_json::from_slice(&output.stdout).ok()?;
                let m = monitors
                    .iter()
                    .find(|m| m.focused)
                    .or_else(|| monitors.first())?;
                let (w, h) = if m.transform % 2 == 1 {
                    (m.height, m.width)
                } else {
                    (m.width, m.height)
                };
                return Some(channel::normalize_display_size(w, h));
            }
            Some(_) => return None,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn detect_display_size() -> (u32, u32) {
    if let Ok(raw) = env::var("FROSTLIGHT_UNLOCK_SIZE")
        && let Some(size) = parse_size_env(&raw)
    {
        return size;
    }
    if let Some(size) = hyprland_display_size() {
        return size;
    }
    channel::DEFAULT_DISPLAY_SIZE
}

fn last_unit_error(unit: &str) -> Option<String> {
    let out = Command::new("journalctl")
        .args([
            "--user",
            "-u",
            unit,
            "--since=-2min",
            "-n",
            "12",
            "--no-pager",
            "-o",
            "cat",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .rev()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("Error:").map(|s| s.trim().to_owned()))
        .filter(|s| !s.is_empty())
}

pub fn ensure_unlocked(machine: &Machine) -> Result<()> {
    let _lock = acquire_lock(machine)?;
    let unit = unit_name(machine);

    // A service that is finishing Screen Sharing teardown is not active, but
    // its name and the Mac connection are not free until it has exited.
    if unit_deactivating(&unit) {
        stop_previous_unit(&unit)?;
    }

    if unit_active(&unit) {
        let obs = probe::observe(machine, None)?;
        if !obs.locked {
            ensure!(
                obs.status.has_active_main_display(),
                "Unlock service is running, but Mac virtual display is not unlocked and ready"
            );
            return Ok(());
        }
        // Fallback for a service whose lock watcher stopped. Stopping blocks until it exits.
        stop_previous_unit(&unit)?;
    }

    // The service may also have started stopping between the checks above.
    if unit_deactivating(&unit) {
        stop_previous_unit(&unit)?;
    }

    let initial = probe::observe(machine, None)?;
    if !initial.locked {
        return Ok(());
    }

    let exe = fs::canonicalize(env::current_exe().context("locating frostlight-unlock")?)
        .context("resolving frostlight-unlock path")?;
    let mut cmd = Command::new("systemd-run");
    cmd.args([
        "--user",
        "--quiet",
        "--collect",
        "--service-type=notify",
        "--unit",
        &unit,
        "--property=RuntimeMaxSec=7d",
        "--property=TimeoutStartSec=5min",
        "--property=LimitCORE=0",
        "--property=TimeoutStopSec=10s",
        // Signal only the service itself so it can observe Screen Sharing
        // teardown before systemd removes the remaining processes.
        "--property=KillMode=mixed",
    ]);
    for var in [
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "XDG_CURRENT_DESKTOP",
        "FROSTLIGHT_UNLOCK_SIZE",
        "FROSTLIGHT_UNLOCK_POINTER_SCALE",
        "FROSTLIGHT_UNLOCK_MARKER",
        "FROSTLIGHT_UNLOCK_ATTEMPT",
    ] {
        if let Ok(val) = env::var(var)
            && !val.is_empty()
            && !val.contains('\0')
        {
            cmd.arg(format!("--setenv={var}={val}"));
        }
    }
    let status = cmd
        .arg(&exe)
        .args(["--machine", &machine.selector(), "serve"])
        .status()
        .context("starting frostlight-unlock systemd user service")?;
    if !status.success() {
        if let Some(detail) = last_unit_error(&unit) {
            bail!("{detail}");
        }
        bail!("Mac unlock failed");
    }
    Ok(())
}

pub fn status(machine: &Machine) -> Result<()> {
    let obs = probe::observe(machine, None)?;
    let running = unit_active(&unit_name(machine));
    println!(
        "Mac {}. Frostlight unlock {}",
        if obs.locked { "locked" } else { "unlocked" },
        if running { "running" } else { "inactive" }
    );
    Ok(())
}

pub fn stop(machine: &Machine) -> Result<()> {
    let prev = probe::observe(machine, None).ok();
    let was_unlocked_virtual = prev
        .as_ref()
        .is_some_and(|o| !o.locked && o.status.has_active_main_display());

    let unit = unit_name(machine);
    let _ = Command::new("systemctl")
        .args(["--user", "stop", &unit])
        .stdin(Stdio::null())
        .status();

    let _lock = acquire_lock(machine)?;
    ensure!(
        !unit_active(&unit),
        "Frostlight unlock service is still active"
    );

    let deadline = Instant::now() + STOP_LOCK_TIMEOUT;
    let locked_obs = loop {
        if let Ok(obs) = probe::observe(machine, None)
            && obs.locked
        {
            break obs;
        }
        if Instant::now() >= deadline {
            bail!("Mac did not confirm locked state within 10 seconds");
        }
        thread::sleep(STOP_LOCK_POLL);
    };

    if was_unlocked_virtual
        && let Some(before) = prev
        && before.status.session_id == locked_obs.status.session_id
        && before.status.user == locked_obs.status.user
    {
        probe::finish_unlock(machine, locked_obs.status.session_id)?;
    }

    println!("Mac locked");
    Ok(())
}

pub fn serve(machine: &Machine) -> Result<()> {
    // Declared first so it is dropped after the tunnel and pointer server.
    let mut lifecycle = crate::lifecycle::Lifecycle::new()?;
    let initial = probe::observe(machine, None)?;
    ensure!(initial.locked, "Mac is already unlocked");
    let session_id = initial.status.session_id;
    let user = initial.status.user.clone();
    let initial_display_id = initial.status.main_display_id();

    let warm_host = machine.host.clone();
    let deadline = crate::reconnect::DeadlineGuard::new();
    let warm_deadline = Arc::clone(&deadline.0);
    let warmup = thread::spawn(move || -> Result<Tunnel> {
        let mut tun = Tunnel::open(&warm_host)?;
        tun.set_deadline(&warm_deadline);
        let (r, w) = tun.io_mut();
        auth::hello(r, w)?;
        Ok(tun)
    });

    let mut pending = Some(password::prompt(&user, &machine.host)?);

    deadline.arm();
    let recheck = probe::observe_for_reconnect(machine, session_id, &user, &deadline.0)?;
    ensure!(
        recheck.locked,
        "Mac was unlocked while waiting for password"
    );

    let initial_tunnel = match warmup.join() {
        Ok(result) => result,
        Err(_) => bail!("Screen Sharing connection thread panicked"),
    };

    let target_size = detect_display_size();
    let (session, wrap_key) = crate::reconnect::connect_and_login(
        machine,
        session_id,
        &user,
        pending.as_ref().expect("pending password"),
        initial_tunnel,
        &deadline.0,
    )?;
    drop(deadline);
    let crate::reconnect::Session {
        guard: mut tunnel_guard,
        mut reader,
        mut writer,
    } = session;
    tunnel_guard.attach_lifecycle(Arc::clone(&lifecycle.shared), &reader, &writer)?;
    lifecycle.start(&machine.host, tunnel_guard.pid(), session_id, &user);
    let (mut tx, mut rx) = channel::start(&mut reader, &mut writer, wrap_key, target_size)?;
    let activated_at = Instant::now();

    let reader_alive = Arc::new(AtomicBool::new(true));
    let server_ready = Arc::new(AtomicBool::new(false));
    let reader_flag = Arc::clone(&reader_alive);
    let ready_flag = Arc::clone(&server_ready);
    let reader_lifecycle = Arc::clone(&lifecycle.shared);
    thread::spawn(move || {
        while rx.receive(&mut reader).is_ok() {
            ready_flag.store(true, Ordering::SeqCst);
        }
        reader_flag.store(false, Ordering::SeqCst);
        reader_lifecycle.channel_closed();
    });

    loop {
        if lifecycle.shared.stop_requested() {
            drop(pending);
            bail!("Unlock service stopped during startup");
        }
        if !reader_alive.load(Ordering::SeqCst) {
            drop(pending);
            bail!("Screen Sharing control channel closed");
        }

        let obs = probe::observe(machine, Some((session_id, &user)))?;
        if !obs.locked && obs.status.display_ready_for(target_size) {
            break;
        }

        if pending.is_some()
            && obs.locked
            && obs.status.secure_login
            && obs.status.display_ready_for(target_size)
        {
            let new_display_id = obs.status.displays[0].id;
            if Some(new_display_id) != initial_display_id {
                probe::confirm_remote_input(
                    machine,
                    session_id,
                    new_display_id,
                    activated_at,
                    &reader_alive,
                    &server_ready,
                    &mut tx,
                    &mut writer,
                )?;

                let fresh = probe::observe(machine, Some((session_id, &user)))?;
                if !fresh.locked && fresh.status.display_ready_for(target_size) {
                    break;
                }
                ensure!(
                    fresh
                        .status
                        .can_submit(session_id, &user, new_display_id, target_size),
                    "Mac state changed before password delivery"
                );
                let pw = pending.take().expect("pending password present");
                tx.unlock(&mut writer, &pw)?;
                drop(pw);
            }
        }

        if activated_at.elapsed() >= STARTUP_TIMEOUT {
            drop(pending);
            bail!("Timed out waiting for Mac to unlock");
        }
        thread::sleep(STARTUP_POLL_DELAY);
    }

    drop(pending);
    let _pointer = match input_socket_path(machine).and_then(bind_pointer_listener) {
        Ok((path, listener)) => ChannelGuard::Server(PointerServer::spawn(
            path,
            listener,
            tx,
            writer,
            pointer_size(target_size),
            Arc::clone(&reader_alive),
        )),
        Err(e) => {
            eprintln!("Unlock pointer socket disabled: {e:#}");
            ChannelGuard::Idle(writer)
        }
    };
    lifecycle.activate();
    if let Err(e) = lifecycle
        .check_ready(session_id, &user)
        .and_then(|()| notify_ready())
    {
        lifecycle.prepare_close();
        drop(tunnel_guard);
        drop(_pointer);
        return Err(e);
    }

    lifecycle.wait(session_id, &user);
    lifecycle.prepare_close();
    // Close the tunnel first to unblock any pointer write, then stop the
    // pointer server. Dropping lifecycle waits for Screen Sharing teardown.
    drop(tunnel_guard);
    drop(_pointer);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn pointer_command_parsing() -> Result<()> {
        let size = (2880, 1864);
        assert_eq!(
            PointerCommand::parse("P 1 32768 32768", size)?,
            PointerCommand::Pointer {
                mask: 1,
                x: 1440,
                y: 932,
            }
        );
        assert_eq!(
            PointerCommand::parse("C 4 65535 0", size)?,
            PointerCommand::Click {
                mask: 4,
                x: 2879,
                y: 0,
            }
        );
        assert_eq!(
            PointerCommand::parse("XC 1 5000 5000", size)?,
            PointerCommand::Click {
                mask: 1,
                x: 2879,
                y: 1863,
            }
        );
        assert_eq!(
            PointerCommand::parse("X 0 123 456", size)?,
            PointerCommand::Pointer {
                mask: 0,
                x: 123,
                y: 456,
            }
        );
        for bad in [
            "",
            "P 8 0 0",
            "C 0 100 100",
            "XC 0 10 10",
            "P 1 10",
            "P 1 10 20 30",
            "Z 1 10 20",
        ] {
            assert!(PointerCommand::parse(bad, size).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn pointer_server_forwards_encrypted_events_and_clicks() -> Result<()> {
        let key = [0x31u8; 16];
        let iv = [0x42u8; 16];
        let tx = channel::Tx::new(&key, &iv);
        let mut rx = channel::Rx::new(&key, &iv);

        let tcp = TcpListener::bind("127.0.0.1:0")?;
        let addr = tcp.local_addr()?;
        let writer = TcpStream::connect(addr)?;
        let (mut rfb_peer, _) = tcp.accept()?;
        rfb_peer.set_read_timeout(Some(Duration::from_secs(2)))?;

        let dir = env::temp_dir().join(format!("frostlight-unlock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let sock_path = dir.join("unlock.sock");
        let (path, listener) = bind_pointer_listener(sock_path)?;
        let reader_alive = Arc::new(AtomicBool::new(true));
        let server = PointerServer::spawn(
            path.clone(),
            listener,
            tx,
            writer,
            (2880, 1864),
            Arc::clone(&reader_alive),
        );

        // Persistent viewer connection stays open while a one-shot CLI click also runs.
        let mut viewer = UnixStream::connect(&path)?;
        viewer.write_all(b"P 0 0 0\nP 1 32768 32768\n")?;
        viewer.flush()?;
        assert_eq!(rx.receive(&mut rfb_peer)?, channel::pointer_event(0, 0, 0));
        assert_eq!(
            rx.receive(&mut rfb_peer)?,
            channel::pointer_event(1, 1440, 932)
        );

        send_click_to_socket(&path, 500, 400, 1)?;
        assert_eq!(
            rx.receive(&mut rfb_peer)?,
            channel::pointer_event(0, 500, 400)
        );
        assert_eq!(
            rx.receive(&mut rfb_peer)?,
            channel::pointer_event(1, 500, 400)
        );
        assert_eq!(
            rx.receive(&mut rfb_peer)?,
            channel::pointer_event(0, 500, 400)
        );

        drop(viewer);
        drop(server);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn only_collected_unlock_units_are_treated_as_gone() {
        assert!(unit_gone("LoadState=not-found\nActiveState=inactive\nMainPID=0\n"));
        assert!(!unit_gone("LoadState=loaded\nActiveState=inactive\nMainPID=0\n"));
        assert!(!unit_gone("LoadState=loaded\nActiveState=deactivating\nMainPID=42\n"));
        assert!(!unit_gone("LoadState=not-found\nActiveState=inactive\nMainPID=42\n"));
        assert!(!unit_gone(""));
    }
}
