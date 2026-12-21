use crate::{auth, channel, password, probe, tunnel::Tunnel};
use anyhow::{Context, Result, bail, ensure};
use frostlight_session::settings::{Machine, cache};
use serde::Deserialize;
use std::env;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(25);
const STARTUP_POLL_DELAY: Duration = Duration::from_millis(40);
const MONITOR_INTERVAL: Duration = Duration::from_secs(5);
const STOP_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_LOCK_POLL: Duration = Duration::from_millis(250);

pub fn unit_name(machine: &Machine) -> String {
    format!("frostlight-unlock-{}.service", machine.id)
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
    Some(channel::normalize_display_size(w.parse().ok()?, h.parse().ok()?))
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

    if unit_active(&unit) {
        let obs = probe::observe(machine, None)?;
        ensure!(
            !obs.locked && obs.status.has_active_main_display(),
            "Unlock service is running, but Mac virtual display is not unlocked and ready"
        );
        return Ok(());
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
    ]);
    for var in [
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "XDG_CURRENT_DESKTOP",
        "FROSTLIGHT_UNLOCK_SIZE",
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
    ensure!(!unit_active(&unit), "Frostlight unlock service is still active");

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
    let initial = probe::observe(machine, None)?;
    ensure!(initial.locked, "Mac is already unlocked");
    let session_id = initial.status.session_id;
    let user = initial.status.user.clone();
    let initial_display_id = initial.status.main_display_id();

    let warm_host = machine.host.clone();
    let warmup = thread::spawn(move || -> Result<Tunnel> {
        let mut tun = Tunnel::open(&warm_host)?;
        let (r, w) = tun.io_mut();
        auth::hello(r, w)?;
        Ok(tun)
    });

    let mut pending = Some(password::prompt(&user, &machine.host)?);

    let recheck = probe::observe(machine, Some((session_id, &user)))?;
    ensure!(
        recheck.locked,
        "Mac was unlocked while waiting for password"
    );

    let open_fresh = || -> Result<Tunnel> {
        let mut fresh = Tunnel::open(&machine.host)?;
        let (r, w) = fresh.io_mut();
        auth::hello(r, w)?;
        Ok(fresh)
    };

    let tunnel = match warmup.join() {
        Ok(Ok(mut warmed)) => {
            if warmed.waiting() {
                warmed
            } else {
                drop(warmed);
                open_fresh()?
            }
        }
        _ => open_fresh()?,
    };

    let target_size = detect_display_size();
    let (_tunnel_guard, mut reader, mut writer) = tunnel.split();
    let wrap_key = auth::login(
        &mut reader,
        &mut writer,
        &user,
        pending.as_ref().expect("pending password"),
    )?;
    let (mut tx, mut rx) = channel::start(&mut reader, &mut writer, wrap_key, target_size)?;
    let activated_at = Instant::now();

    let reader_alive = Arc::new(AtomicBool::new(true));
    let server_ready = Arc::new(AtomicBool::new(false));
    let reader_flag = Arc::clone(&reader_alive);
    let ready_flag = Arc::clone(&server_ready);
    thread::spawn(move || {
        while rx.receive(&mut reader).is_ok() {
            ready_flag.store(true, Ordering::SeqCst);
        }
        reader_flag.store(false, Ordering::SeqCst);
    });

    let unlock_display_id = loop {
        if !reader_alive.load(Ordering::SeqCst) {
            drop(pending);
            bail!("Screen Sharing control channel closed");
        }

        let obs = probe::observe(machine, Some((session_id, &user)))?;
        if !obs.locked && obs.status.display_ready_for(target_size) {
            break obs.status.displays[0].id;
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
                    break fresh.status.displays[0].id;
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
    };

    drop(pending);
    notify_ready()?;

    let mut query_errors = 0u32;
    loop {
        thread::sleep(MONITOR_INTERVAL);
        if !reader_alive.load(Ordering::SeqCst) {
            eprintln!("Screen Sharing control channel closed");
            break;
        }
        match probe::query_console(machine) {
            Ok(st) => {
                query_errors = 0;
                if !st.console || st.session_id != session_id || st.user != user {
                    eprintln!("Mac console session changed");
                    break;
                }
                if st.locked == Some(true) {
                    eprintln!("Mac locked");
                    break;
                }
                if !st.unlock_display_active(unlock_display_id, target_size) {
                    eprintln!("Virtual display no longer active");
                    break;
                }
                // `st.locked == None` (e.g. Secure Input active in a password
                // prompt or terminal) is not a lock; keep the session alive.
            }
            Err(e) => {
                query_errors += 1;
                eprintln!("Console poll error ({query_errors}): {e:#}");
                if query_errors >= 3 {
                    break;
                }
            }
        }
    }

    Ok(())
}
