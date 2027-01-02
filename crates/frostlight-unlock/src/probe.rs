use crate::auth::validate_user;
use crate::channel::Tx;
use anyhow::{Context, Result, bail, ensure};
use frostlight_session::connection::{BRIDGE, client, destination, transport};
use frostlight_session::settings::Machine;
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const PROBE_DELAYS_MS: [u64; 8] = [150, 500, 900, 1350, 1850, 2350, 3000, 3800];
const SERVER_READY_TIMEOUT: Duration = Duration::from_secs(4);
const PROBE_READ_TIMEOUT: Duration = Duration::from_secs(3);
const OBSERVE_MAX_RETRIES: usize = 8;
const OBSERVE_RETRY_DELAY: Duration = Duration::from_millis(50);
const SSH_CMD_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct DisplayInfo {
    pub id: u64,
    pub main: bool,
    pub active: bool,
    pub asleep: bool,
    pub mirror_of: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub pixels_w: u32,
    pub pixels_h: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ConsoleStatus {
    pub console: bool,
    pub user: String,
    pub session_id: u64,
    pub foreground: bool,
    pub locked: Option<bool>,
    pub lock_confirmed: bool,
    pub lock_flag_present: bool,
    pub secure_login: bool,
    pub displays: Vec<DisplayInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedConsole {
    pub status: ConsoleStatus,
    pub locked: bool,
}

impl ConsoleStatus {
    pub fn has_active_main_display(&self) -> bool {
        self.displays
            .iter()
            .any(|d| d.main && d.active && !d.asleep)
    }

    pub fn display_ready_for(&self, size: (u32, u32)) -> bool {
        matches!(
            self.displays.as_slice(),
            [d] if d.main && d.active && !d.asleep && d.pixels_w == size.0 && d.pixels_h == size.1
        )
    }

    pub fn unlock_display_active(&self, display_id: u64, size: (u32, u32)) -> bool {
        self.displays.iter().any(|d| {
            d.id == display_id
                && d.main
                && d.active
                && !d.asleep
                && d.pixels_w == size.0
                && d.pixels_h == size.1
        })
    }

    pub fn main_display_id(&self) -> Option<u64> {
        self.displays.iter().find(|d| d.main).map(|d| d.id)
    }

    pub fn can_submit(&self, session_id: u64, user: &str, display_id: u64, size: (u32, u32)) -> bool {
        self.console
            && self.session_id == session_id
            && self.user == user
            && self.locked == Some(true)
            && self.secure_login
            && self.display_ready_for(size)
            && self.displays.first().map(|d| d.id) == Some(display_id)
    }
}

pub fn observe_with<F, S>(
    expected: Option<(u64, &str)>,
    mut fetch: F,
    mut sleep_fn: S,
) -> Result<ObservedConsole>
where
    F: FnMut() -> Result<ConsoleStatus>,
    S: FnMut(Duration),
{
    let mut pinned = expected.map(|(sid, user)| (sid, user.to_owned()));
    for attempt in 0..=OBSERVE_MAX_RETRIES {
        let status = fetch()?;
        ensure!(status.console, "Mac user does not own the active console");
        ensure!(status.session_id > 0, "Mac console session ID is missing");
        validate_user(&status.user)?;

        if let Some((exp_sid, exp_user)) = &pinned {
            ensure!(
                status.session_id == *exp_sid && status.user == *exp_user,
                "Mac console session changed"
            );
        } else {
            pinned = Some((status.session_id, status.user.clone()));
        }

        if let Some(locked) = status.locked {
            return Ok(ObservedConsole { status, locked });
        }
        if attempt < OBSERVE_MAX_RETRIES {
            sleep_fn(OBSERVE_RETRY_DELAY);
        }
    }
    bail!("Mac lock state remained indeterminate after {OBSERVE_MAX_RETRIES} retries")
}

pub fn query_console(machine: &Machine) -> Result<ConsoleStatus> {
    let output = run_bridge_command(machine, "unlock-console")?;
    let line = std::str::from_utf8(&output)
        .context("invalid UTF-8 from unlock-console")?
        .trim();
    serde_json::from_str(line).context("parsing unlock-console JSON")
}

pub fn observe(machine: &Machine, expected: Option<(u64, &str)>) -> Result<ObservedConsole> {
    observe_with(expected, || query_console(machine), thread::sleep)
}

/// One blocking console observation used before reconnecting. No polling or
/// timed retries; the shared deadline kills the SSH process if it stalls.
pub fn observe_for_reconnect(
    machine: &Machine,
    session_id: u64,
    user: &str,
    deadline: &std::sync::Arc<crate::reconnect::Deadline>,
) -> Result<ObservedConsole> {
    ensure!(destination(&machine.host), "invalid SSH destination");
    let mut child = transport(&machine.host, None, false)
        .arg(format!("{BRIDGE} unlock-console"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("checking the Mac console before reconnecting")?;
    let registration = deadline.register(child.id());
    let mut stdout = child
        .stdout
        .take()
        .context("console probe stdout missing")?;
    let mut stderr = child
        .stderr
        .take()
        .context("console probe stderr missing")?;
    let errors = thread::spawn(move || {
        let mut data = Vec::new();
        let _ = stderr.read_to_end(&mut data);
        data
    });
    let mut out = Vec::new();
    let read = stdout.read_to_end(&mut out);

    // Wait for exit without reaping, then unregister before reaping.
    let waited = loop {
        // SAFETY: info is valid and child has not been reaped.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                child.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            break Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            break Err(e);
        }
    };
    if waited.is_err() || read.is_err() {
        let _ = child.kill();
    }
    drop(registration);
    let status = child.wait()?;
    let errors = errors.join().unwrap_or_default();
    waited?;
    read?;
    ensure!(
        status.success(),
        "checking the Mac console before reconnecting failed: {}",
        String::from_utf8_lossy(&errors)
            .lines()
            .next()
            .unwrap_or("")
    );
    let status: ConsoleStatus =
        serde_json::from_slice(&out).context("parsing the Mac console state")?;
    ensure!(status.console, "Mac user does not own the active console");
    ensure!(
        status.session_id == session_id && status.user == user,
        "Mac console session changed"
    );
    let locked = status
        .locked
        .context("Mac lock state is indeterminate; no credentials sent")?;
    Ok(ObservedConsole { status, locked })
}

pub fn finish_unlock(machine: &Machine, session_id: u64) -> Result<()> {
    ensure!(session_id > 0, "invalid session ID");
    let _ = run_bridge_command(machine, &format!("unlock-finish {session_id}"))?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeOutcome {
    Confirmed,
    Missed,
}

pub fn run_probe_exchange<FRead, FAlive, FPulse>(
    mut read_byte: FRead,
    mut reader_alive: FAlive,
    mut send_pulse: FPulse,
) -> Result<ProbeOutcome>
where
    FRead: FnMut() -> Result<Option<u8>>,
    FAlive: FnMut() -> bool,
    FPulse: FnMut() -> Result<()>,
{
    let ready = read_byte()?.context("unlock-probe closed before ready marker")?;
    match ready {
        b'R' => {}
        other => bail!("{}", probe_marker_error(other)),
    }
    ensure!(reader_alive(), "Screen Sharing control channel closed");
    send_pulse()?;

    let result = read_byte()?.context("unlock-probe closed before result marker")?;
    match result {
        b'Y' => Ok(ProbeOutcome::Confirmed),
        b'N' => Ok(ProbeOutcome::Missed),
        other => bail!("{}", probe_marker_error(other)),
    }
}

fn probe_marker_error(marker: u8) -> String {
    match marker {
        b'L' => "Mac left secure login screen during input probe".into(),
        b'D' => "Mac display topology changed during input probe".into(),
        b'I' => "Mac virtual display became inactive or asleep during input probe".into(),
        b'M' => "A modifier key is already held on the Mac; unlock cancelled".into(),
        b'X' => "Unexpected keyboard activity detected on the Mac; unlock cancelled".into(),
        other => format!("Unexpected unlock-probe marker byte 0x{other:02x}"),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn confirm_remote_input<W: Write>(
    machine: &Machine,
    session_id: u64,
    display_id: u64,
    activated_at: Instant,
    reader_alive: &AtomicBool,
    server_ready: &AtomicBool,
    tx: &mut Tx,
    writer: &mut W,
) -> Result<()> {
    ensure!(destination(&machine.host), "invalid SSH destination");
    // Wait until screensharingd finishes its display-change semaphore and sends
    // its first encrypted server record (before which it ignores all key events).
    let ready_deadline = activated_at + SERVER_READY_TIMEOUT;
    while !server_ready.load(Ordering::SeqCst) && Instant::now() < ready_deadline {
        ensure!(
            reader_alive.load(Ordering::SeqCst),
            "Screen Sharing control channel closed"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let ready_at = Instant::now();
    let mut use_mux = true;
    for delay_ms in PROBE_DELAYS_MS {
        let target = ready_at + Duration::from_millis(delay_ms);
        if let Some(wait) = target.checked_duration_since(Instant::now()) {
            thread::sleep(wait);
        }

        let mux = if use_mux {
            client::path(machine, false)
        } else {
            None
        };
        match run_probe_once(
            machine,
            session_id,
            display_id,
            mux.as_deref(),
            reader_alive,
            tx,
            writer,
        ) {
            Ok(ProbeOutcome::Confirmed) => return Ok(()),
            Ok(ProbeOutcome::Missed) => {}
            Err(ProbeRunError::MuxTransport) if mux.is_some() => {
                use_mux = false;
                machine.connection_lost();
                match run_probe_once(
                    machine,
                    session_id,
                    display_id,
                    None,
                    reader_alive,
                    tx,
                    writer,
                ) {
                    Ok(ProbeOutcome::Confirmed) => return Ok(()),
                    Ok(ProbeOutcome::Missed) => {}
                    Err(ProbeRunError::Other(err)) => return Err(err),
                    Err(ProbeRunError::MuxTransport) => {
                        bail!("unlock-probe closed before ready marker")
                    }
                }
            }
            Err(ProbeRunError::MuxTransport) => {
                bail!("unlock-probe closed before ready marker")
            }
            Err(ProbeRunError::Other(err)) => return Err(err),
        }
    }
    bail!("Remote input not confirmed. Unlock cancelled.")
}

enum ProbeRunError {
    MuxTransport,
    Other(anyhow::Error),
}

fn run_probe_once<W: Write>(
    machine: &Machine,
    session_id: u64,
    display_id: u64,
    mux: Option<&Path>,
    reader_alive: &AtomicBool,
    tx: &mut Tx,
    writer: &mut W,
) -> std::result::Result<ProbeOutcome, ProbeRunError> {
    let mut ssh = transport(&machine.host, mux, false);
    ssh.arg(format!("{BRIDGE} unlock-probe {session_id} {display_id}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = ssh
        .spawn()
        .context("spawning unlock-probe over SSH")
        .map_err(ProbeRunError::Other)?;
    let mut stdout = child
        .stdout
        .take()
        .context("missing unlock-probe stdout")
        .map_err(ProbeRunError::Other)?;

    let mut saw_ready = false;
    let outcome = run_probe_exchange(
        || {
            let byte = read_byte_timeout(&mut stdout, PROBE_READ_TIMEOUT)?;
            if byte == Some(b'R') {
                saw_ready = true;
            }
            Ok(byte)
        },
        || reader_alive.load(Ordering::SeqCst),
        || tx.shift_pulse(writer),
    );

    match outcome {
        Ok(res) => {
            reap_child(&mut child, false);
            Ok(res)
        }
        Err(err) => {
            let status = reap_child(&mut child, saw_ready);
            if mux.is_some() && !saw_ready && status.is_some_and(|s| s.code() == Some(255)) {
                return Err(ProbeRunError::MuxTransport);
            }
            Err(ProbeRunError::Other(err))
        }
    }
}

fn reap_child(child: &mut Child, kill_first: bool) -> Option<ExitStatus> {
    if kill_first {
        let _ = child.kill();
        return child.wait().ok();
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                return child.wait().ok();
            }
        }
    }
}

fn run_bridge_once(
    machine: &Machine,
    subcommand: &str,
    mux: Option<&Path>,
) -> Result<(Vec<u8>, ExitStatus, String)> {
    let mut ssh = transport(&machine.host, mux, false);
    ssh.arg(format!("{BRIDGE} {subcommand}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = ssh
        .spawn()
        .with_context(|| format!("spawning SSH bridge `{subcommand}`"))?;
    let mut stdout = child.stdout.take().context("missing SSH stdout")?;
    let mut stderr = child.stderr.take().context("missing SSH stderr")?;

    let deadline = Instant::now() + SSH_CMD_TIMEOUT;
    let out = read_all_until(&mut stdout, deadline)
        .with_context(|| format!("reading stdout from `{subcommand}`"))?;
    let status = wait_until(&mut child, deadline)?;
    let mut err_buf = Vec::new();
    if !status.success() {
        let _ = stderr.read_to_end(&mut err_buf);
    }
    let first = String::from_utf8_lossy(&err_buf)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    Ok((out, status, first))
}

fn run_bridge_command(machine: &Machine, subcommand: &str) -> Result<Vec<u8>> {
    ensure!(destination(&machine.host), "invalid SSH destination");
    let mux = client::path(machine, false);
    let (out, status, first) = run_bridge_once(machine, subcommand, mux.as_deref())?;
    let (out, status, first) = if !status.success() && mux.is_some() && status.code() == Some(255) {
        machine.connection_lost();
        run_bridge_once(machine, subcommand, None)?
    } else {
        (out, status, first)
    };
    if !status.success() {
        if first.is_empty() {
            bail!("Mac `{subcommand}` exited with status {status}");
        }
        bail!("{first}");
    }
    Ok(out)
}

fn poll_readable(fd: RawFd, timeout: Duration) -> Result<bool> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        let ms = rem.as_millis().min(i32::MAX as u128) as libc::c_int;
        // SAFETY: `pfd` points to a valid `libc::pollfd` for 1 descriptor.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error().into());
        }
        return Ok(rc > 0);
    }
}

fn read_byte_timeout<R: Read + AsRawFd>(reader: &mut R, timeout: Duration) -> Result<Option<u8>> {
    if !poll_readable(reader.as_raw_fd(), timeout)? {
        bail!("timed out waiting for unlock-probe marker");
    }
    let mut b = [0u8; 1];
    match reader.read(&mut b)? {
        0 => Ok(None),
        1 => Ok(Some(b[0])),
        _ => unreachable!(),
    }
}

fn read_all_until<R: Read + AsRawFd>(reader: &mut R, deadline: Instant) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            bail!("Mac did not respond within {} seconds", SSH_CMD_TIMEOUT.as_secs());
        };
        if !poll_readable(reader.as_raw_fd(), rem)? {
            bail!("Mac did not respond within {} seconds", SSH_CMD_TIMEOUT.as_secs());
        }
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&chunk[..n]);
        ensure!(out.len() <= 65535, "Mac bridge response exceeded 65535 bytes");
    }
}

fn wait_until(child: &mut Child, deadline: Instant) -> Result<std::process::ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Mac command timed out");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn sample_display(id: u64) -> DisplayInfo {
        DisplayInfo {
            id,
            main: true,
            active: true,
            asleep: false,
            mirror_of: 0,
            x: 0,
            y: 0,
            width: 1920,
            height: 1280,
            pixels_w: 3840,
            pixels_h: 2560,
        }
    }

    fn sample_status(locked: Option<bool>, display_id: u64) -> ConsoleStatus {
        ConsoleStatus {
            console: true,
            user: "alice".into(),
            session_id: 100008,
            foreground: locked == Some(false),
            locked,
            lock_confirmed: locked == Some(true),
            lock_flag_present: true,
            secure_login: locked == Some(true),
            displays: vec![sample_display(display_id)],
        }
    }

    #[test]
    fn can_submit_and_display_ready_guards() {
        let size = (3840, 2560);
        let st = sample_status(Some(true), 2);
        assert!(st.display_ready_for(size));
        assert!(st.can_submit(100008, "alice", 2, size));

        // Mismatched session, user, or display ID rejected.
        assert!(!st.can_submit(100009, "alice", 2, size));
        assert!(!st.can_submit(100008, "bob", 2, size));
        assert!(!st.can_submit(100008, "alice", 3, size));

        // Unlocked, indeterminate, or non-secure login rejected.
        assert!(!sample_status(Some(false), 2).can_submit(100008, "alice", 2, size));
        assert!(!sample_status(None, 2).can_submit(100008, "alice", 2, size));
        let mut no_secure = st.clone();
        no_secure.secure_login = false;
        assert!(!no_secure.can_submit(100008, "alice", 2, size));

        // Multiple displays rejected during login, but secondary window stage allowed post-unlock.
        let mut two_displays = st.clone();
        let mut stage = sample_display(3);
        stage.main = false;
        two_displays.displays.push(stage);
        assert!(!two_displays.display_ready_for(size));
        assert!(!two_displays.can_submit(100008, "alice", 2, size));
        assert!(two_displays.unlock_display_active(2, size));
        assert!(two_displays.has_active_main_display());
        assert!(!two_displays.unlock_display_active(3, size));

        let mut wrong_res = st.clone();
        wrong_res.displays[0].pixels_w = 1920;
        assert!(!wrong_res.display_ready_for(size));
        assert!(!wrong_res.can_submit(100008, "alice", 2, size));
    }

    #[test]
    fn observe_retries_indeterminate_lock_and_checks_identity() -> Result<()> {
        // Succeeds on final retry.
        let mut seq: VecDeque<_> = (0..OBSERVE_MAX_RETRIES)
            .map(|_| sample_status(None, 2))
            .chain(std::iter::once(sample_status(Some(true), 2)))
            .collect();
        let mut sleeps = 0;
        let obs = observe_with(
            Some((100008, "alice")),
            || Ok(seq.pop_front().unwrap()),
            |_| sleeps += 1,
        )?;
        assert!(obs.locked);
        assert_eq!(sleeps, OBSERVE_MAX_RETRIES);

        // Fails if still indeterminate after OBSERVE_MAX_RETRIES retries.
        let mut all_null = VecDeque::from(vec![sample_status(None, 2); OBSERVE_MAX_RETRIES + 1]);
        assert!(
            observe_with(
                Some((100008, "alice")),
                || Ok(all_null.pop_front().unwrap()),
                |_| {},
            )
            .is_err()
        );

        // Fails immediately if session ID or user changes between retries.
        let mut changed = sample_status(Some(true), 2);
        changed.session_id = 100009;
        let mut seq2 = VecDeque::from([sample_status(None, 2), changed]);
        assert!(observe_with(None, || Ok(seq2.pop_front().unwrap()), |_| {}).is_err());

        // Fails if console == false.
        let mut off_console = sample_status(Some(true), 2);
        off_console.console = false;
        assert!(observe_with(None, || Ok(off_console.clone()), |_| {}).is_err());

        Ok(())
    }

    #[test]
    fn shift_probe_marker_protocol() -> Result<()> {
        let run = |bytes: &[u8], alive: bool| -> Result<(ProbeOutcome, bool)> {
            let mut q = VecDeque::from(bytes.to_vec());
            let mut pulsed = false;
            let outcome = run_probe_exchange(
                || Ok(q.pop_front()),
                || alive,
                || {
                    pulsed = true;
                    Ok(())
                },
            )?;
            Ok((outcome, pulsed))
        };

        assert_eq!(run(b"RY", true)?, (ProbeOutcome::Confirmed, true));
        assert_eq!(run(b"RN", true)?, (ProbeOutcome::Missed, true));

        // Dead reader must abort before sending Shift pulse.
        assert!(run(b"RY", false).is_err());

        // Immediate failure markers before or after 'R'.
        for bad in [&b"L"[..], b"D", b"I", b"M", b"?", b"", b"RX", b"RL", b"RD", b"RI", b"R"] {
            assert!(run(bad, true).is_err(), "should fail on {bad:?}");
        }
        Ok(())
    }
}
