use anyhow::{Context, Result, bail, ensure};
use frostlight_session::connection::{destination, transport};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::auth;
use crate::tunnel::{Tunnel, TunnelGuard};

pub const CAPABILITY: &str = "frostlight-unlock-reconnect-v1";
const RECOVERY_BOUND: Duration = Duration::from_secs(30);
const MAX_ATTEMPTS: usize = 4;

/// Kills registered SSH children only when the recovery deadline expires.
#[derive(Default)]
pub struct Deadline {
    inner: Mutex<DeadlineState>,
    changed: Condvar,
}

#[derive(Default)]
struct DeadlineState {
    end: Option<Instant>,
    next: u64,
    children: HashMap<u64, u32>,
    expired: bool,
    done: bool,
}

impl Deadline {
    #[cfg(test)]
    fn start(bound: Duration) -> Arc<Self> {
        let d = Arc::new(Self::default());
        d.arm(bound);
        d
    }

    fn arm(self: &Arc<Self>, bound: Duration) {
        let end = Instant::now() + bound;
        self.inner.lock().unwrap().end = Some(end);
        let worker = Arc::clone(self);
        thread::spawn(move || {
            let mut st = worker.inner.lock().unwrap();
            while !st.done {
                let now = Instant::now();
                if now >= end {
                    st.expired = true;
                    for pid in st.children.values() {
                        // SAFETY: registered children are unregistered before being reaped.
                        unsafe {
                            libc::kill(*pid as libc::pid_t, libc::SIGKILL);
                        }
                    }
                    worker.changed.notify_all();
                    break;
                }
                st = worker.changed.wait_timeout(st, end - now).unwrap().0;
            }
        });
    }

    fn end(&self) -> Instant {
        self.inner.lock().unwrap().end.expect("deadline armed")
    }

    pub fn register(self: &Arc<Self>, pid: u32) -> Registration {
        let mut st = self.inner.lock().unwrap();
        st.next += 1;
        let id = st.next;
        st.children.insert(id, pid);
        if st.expired {
            // SAFETY: the caller still owns this unreaped child.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        Registration {
            deadline: Arc::clone(self),
            id,
        }
    }

    fn expired(&self) -> bool {
        self.inner.lock().unwrap().expired
    }

    fn finish(&self) -> bool {
        let mut st = self.inner.lock().unwrap();
        if !st.done && st.end.is_some_and(|end| Instant::now() >= end) {
            st.expired = true;
        }
        st.done = true;
        st.children.clear();
        self.changed.notify_all();
        !st.expired
    }
}

/// Finishes the deadline on every exit path, including errors before login.
pub struct DeadlineGuard(pub Arc<Deadline>);

impl DeadlineGuard {
    pub fn new() -> Self {
        Self(Arc::new(Deadline::default()))
    }

    pub fn arm(&self) {
        self.0.arm(RECOVERY_BOUND);
    }
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        self.0.finish();
    }
}

pub struct Registration {
    deadline: Arc<Deadline>,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.deadline
            .inner
            .lock()
            .unwrap()
            .children
            .remove(&self.id);
    }
}

#[derive(Default)]
struct EventState {
    generation: u64,
    attached: bool,
    closed: bool,
}

#[derive(Default)]
struct Events {
    state: Mutex<EventState>,
    changed: Condvar,
}

impl Events {
    fn line(&self, line: &str) {
        let mut st = self.state.lock().unwrap();
        if line.starts_with("Filtering the log data") {
            st.attached = true;
        } else if is_lifecycle_event(line) {
            st.generation += 1;
        } else {
            return;
        }
        self.changed.notify_all();
    }

    fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.changed.notify_all();
    }
}

/// Events only trigger another connection attempt. The RFB handshake itself
/// determines whether Screen Sharing is ready. Ignore the connection and
/// disconnection messages produced by our own failed attempts.
fn is_lifecycle_event(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    if l.contains("launchd[") {
        return l.contains("com.apple.screensharing")
            && (l.contains("service inactive")
                || l.contains("service exited")
                || l.contains("exited with")
                || l.contains("spawned"));
    }
    l.contains("ssagent_disconnectallcomplete_rpc")
        || l.contains("screenstate_restore")
        || l.contains("kcgsdisplaydidreconfigure")
        || l.contains("display change finished")
        || l.contains("daemon gone")
}

pub(crate) fn quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

fn watcher_command() -> String {
    let predicate = r#"process == "screensharingd" OR process == "ScreensharingAgent" OR (process == "launchd" AND eventMessage CONTAINS[c] "com.apple.screensharing")"#;
    watcher_command_with(&format!(
        "/usr/bin/log stream --style compact --predicate {}",
        quote(predicate)
    ))
}

fn watcher_command_with(producer: &str) -> String {
    // The supervisor exits when either the log producer exits or the client
    // closes stdin, which closes the SSH channel in both cases.
    let script = format!(
        concat!(
            "exec 3<&0; p=; m=; ",
            "trap 'kill $p $m 2>/dev/null; exit 0' HUP INT TERM; ",
            "{} 3<&- 2>/dev/null & p=$!; ",
            "(read -r _ <&3; kill -TERM $$ 2>/dev/null) >/dev/null 2>&1 & m=$!; ",
            "wait $p; kill $m 2>/dev/null; exit 0"
        ),
        producer
    );
    format!("exec /bin/sh -c {}", quote(&script))
}

struct Watcher {
    child: Child,
    stdin: Option<ChildStdin>,
    events: Arc<Events>,
    registration: Option<Registration>,
}

impl Watcher {
    fn start(host: &str, deadline: &Arc<Deadline>) -> Result<Self> {
        ensure!(destination(host), "invalid SSH destination");
        let mut child = transport(host, None, false)
            .arg(watcher_command())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting Screen Sharing event watcher on the Mac")?;
        let registration = deadline.register(child.id());
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().context("watcher stdout missing")?;
        let events = Arc::new(Events::default());
        let ev = Arc::clone(&events);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => ev.line(&line),
                    Err(_) => break,
                }
            }
            ev.close();
        });
        Ok(Self {
            child,
            stdin,
            events,
            registration: Some(registration),
        })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stdin.take();
        self.registration.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

trait RecoveryEvents {
    fn generation(&self) -> u64;
    fn wait(&mut self, after: Option<u64>, end: Instant) -> Result<()>;
}

impl RecoveryEvents for Watcher {
    fn generation(&self) -> u64 {
        self.events.state.lock().unwrap().generation
    }

    fn wait(&mut self, after: Option<u64>, end: Instant) -> Result<()> {
        let mut st = self.events.state.lock().unwrap();
        loop {
            let ready = match after {
                None => st.attached,
                Some(g) => st.generation != g,
            };
            if ready {
                return Ok(());
            }
            if st.closed {
                bail!("Screen Sharing event watcher on the Mac stopped");
            }
            let now = Instant::now();
            if now >= end {
                bail!("timed out waiting for Screen Sharing on the Mac to become ready");
            }
            st = self.events.changed.wait_timeout(st, end - now).unwrap().0;
        }
    }
}

pub struct Session {
    pub guard: TunnelGuard,
    pub reader: ChildStdout,
    pub writer: ChildStdin,
}

/// Retry only transport failures that occurred before credentials were sent.
fn recover<I, T, E: RecoveryEvents>(
    initial: Result<I>,
    end: Instant,
    mut start_events: impl FnMut() -> Result<E>,
    mut attempt: impl FnMut(Option<I>, &mut bool) -> Result<T>,
    mut before_retry: impl FnMut() -> Result<()>,
) -> Result<T> {
    let mut sent = false;
    let mut attempts = 1;
    let mut result = match initial {
        Ok(t) => attempt(Some(t), &mut sent),
        Err(e) => Err(e),
    };
    let mut events: Option<E> = None;
    let mut seen = 0;
    loop {
        let err = match result {
            Ok(t) => return Ok(t),
            Err(e) => e,
        };
        if sent || !auth::is_transport_error(&err) {
            return Err(err);
        }
        if attempts >= MAX_ATTEMPTS {
            return Err(err.context(format!(
                "Screen Sharing did not become ready after {MAX_ATTEMPTS} connection attempts; no credentials sent"
            )));
        }
        if Instant::now() >= end {
            return Err(err.context(
                "timed out waiting for Screen Sharing on the Mac to become ready; no credentials sent",
            ));
        }
        let waited = if let Some(ev) = events.as_mut() {
            ev.wait(Some(seen), end)
        } else {
            match start_events() {
                Ok(mut ev) => {
                    // Once subscribed, check the current state immediately. This
                    // covers teardown that finished before the subscription.
                    let r = ev.wait(None, end);
                    events = Some(ev);
                    r
                }
                Err(e) => Err(e),
            }
        };
        waited.with_context(|| format!("Screen Sharing recovery failed after: {err:#}"))?;
        before_retry()?;
        seen = events.as_ref().map(|e| e.generation()).unwrap_or(0);
        attempts += 1;
        result = attempt(None, &mut sent);
    }
}

pub fn connect_and_login(
    machine: &frostlight_session::settings::Machine,
    session_id: u64,
    user: &str,
    password: &[u8],
    initial: Result<Tunnel>,
    deadline: &Arc<Deadline>,
) -> Result<(Session, zeroize::Zeroizing<[u8; 16]>)> {
    let end = deadline.end();

    let result = recover(
        initial,
        end,
        || Watcher::start(&machine.host, deadline),
        |existing, sent| {
            let warmed = existing.is_some();
            let mut tun = match existing {
                Some(t) => t,
                None => Tunnel::open(&machine.host)?,
            };
            tun.set_deadline(deadline);
            if warmed {
                if !tun.waiting() {
                    return Err(auth::TransportClosed.into());
                }
            } else {
                let (r, w) = tun.io_mut();
                auth::hello(r, w)?;
            }
            let (guard, mut reader, mut writer) = tun.split();
            let key = auth::login_with(&mut reader, &mut writer, user, password, &mut || {
                if *sent {
                    bail!("credentials were already sent during this unlock");
                }
                if deadline.expired() {
                    bail!("timed out waiting for Screen Sharing; no credentials sent");
                }
                *sent = true;
                Ok(())
            });
            match key {
                Ok(k) => Ok((
                    Session {
                        guard,
                        reader,
                        writer,
                    },
                    k,
                )),
                Err(e) => {
                    record_if_rejected(&e).context("recording rejected Mac credentials")?;
                    Err(e)
                }
            }
        },
        || {
            let obs = crate::probe::observe_for_reconnect(machine, session_id, user, deadline)?;
            ensure!(
                obs.locked,
                "Mac was unlocked while waiting for Screen Sharing"
            );
            Ok(())
        },
    );

    finish_connection(deadline, result)
}

fn finish_connection<T>(deadline: &Deadline, result: Result<T>) -> Result<T> {
    if deadline.finish() {
        return result;
    }
    // Dropping a successful session closes its tunnel. The watchdog may
    // already have killed it, so an expired connection must not be used.
    match result {
        Ok(_) => bail!("timed out waiting for Screen Sharing on the Mac to become ready"),
        Err(e) => Err(e.context("timed out waiting for Screen Sharing on the Mac to become ready")),
    }
}

fn record_if_rejected(err: &anyhow::Error) -> Result<()> {
    let Some(path) = std::env::var_os("FROSTLIGHT_UNLOCK_MARKER") else {
        return Ok(());
    };
    record_error_at(err, Path::new(&path), || {
        std::env::var("FROSTLIGHT_UNLOCK_ATTEMPT").context("missing unlock attempt identifier")
    })
}

fn record_error_at(
    err: &anyhow::Error,
    path: &Path,
    attempt: impl FnOnce() -> Result<String>,
) -> Result<()> {
    if err
        .chain()
        .any(|cause| cause.downcast_ref::<auth::CredentialRejected>().is_some())
    {
        write_rejection(path, &attempt()?)?;
    }
    Ok(())
}

fn write_rejection(path: &Path, attempt: &str) -> Result<()> {
    ensure!(path.is_absolute(), "unlock marker path must be absolute");
    let parent = path.parent().context("unlock marker has no parent")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let tmp = parent.join(format!(
        ".unlock-rejection-{}-{attempt}",
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| -> io::Result<()> {
        writeln!(f, "credential_failed={now}")?;
        writeln!(f, "attempt={attempt}")?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.context("writing credential failure marker")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[derive(Default)]
    struct FakeEvents {
        waits: std::rc::Rc<Cell<usize>>,
        fail: bool,
    }
    impl RecoveryEvents for FakeEvents {
        fn generation(&self) -> u64 {
            self.waits.get() as u64
        }
        fn wait(&mut self, _after: Option<u64>, _end: Instant) -> Result<()> {
            self.waits.set(self.waits.get() + 1);
            if self.fail {
                bail!("timed out waiting for Screen Sharing");
            }
            Ok(())
        }
    }

    fn eof() -> anyhow::Error {
        anyhow::Error::new(io::Error::from(io::ErrorKind::UnexpectedEof))
            .context("reading RFB server version")
    }

    fn end() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    #[test]
    fn handshake_eof_recovers_without_resending_credentials() {
        let calls = Cell::new(0);
        let sent_count = Cell::new(0);
        let waits = std::rc::Rc::new(Cell::new(0));
        let result = recover::<(), _, _>(
            Err(eof()),
            end(),
            || {
                Ok(FakeEvents {
                    waits: waits.clone(),
                    fail: false,
                })
            },
            |_, sent| {
                calls.set(calls.get() + 1);
                if calls.get() < 2 {
                    return Err(eof());
                }
                *sent = true;
                sent_count.set(sent_count.get() + 1);
                Ok(7)
            },
            || Ok(()),
        );
        assert_eq!(result.unwrap(), 7);
        assert_eq!(calls.get(), 2);
        assert_eq!(sent_count.get(), 1);
        assert_eq!(waits.get(), 2);
    }

    #[test]
    fn never_retries_after_credentials_or_on_rejection() {
        for rejection in [false, true] {
            let calls = Cell::new(0);
            let result: Result<()> = recover(
                Ok(()),
                end(),
                || -> Result<FakeEvents> { panic!("must not start recovery") },
                |_, sent| {
                    calls.set(calls.get() + 1);
                    *sent = true;
                    if rejection {
                        Err(auth::CredentialRejected(1).into())
                    } else {
                        Err(eof())
                    }
                },
                || Ok(()),
            );
            assert!(result.is_err());
            assert_eq!(calls.get(), 1);
        }
    }

    #[test]
    fn recovery_is_bounded_and_protocol_errors_are_not_retried() {
        let calls = Cell::new(0);
        let result: Result<()> = recover::<(), _, _>(
            Err(eof()),
            end(),
            || Ok(FakeEvents::default()),
            |_, _| {
                calls.set(calls.get() + 1);
                Err(eof())
            },
            || Ok(()),
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("no credentials sent"));
        assert_eq!(calls.get(), MAX_ATTEMPTS - 1);

        let result: Result<()> = recover::<(), _, _>(
            Err(eof()),
            end(),
            || {
                Ok(FakeEvents {
                    waits: Default::default(),
                    fail: true,
                })
            },
            |_, _| panic!("no event, no retry"),
            || Ok(()),
        );
        assert!(result.is_err());

        let result: Result<()> = recover::<(), _, _>(
            Err(anyhow::anyhow!("unexpected RFB server version")),
            end(),
            || -> Result<FakeEvents> { panic!("protocol error must not retry") },
            |_, _| panic!("protocol error must not retry"),
            || Ok(()),
        );
        assert!(result.is_err());
    }

    #[test]
    fn lifecycle_events_ignore_connection_chatter() {
        let ev = Events::default();
        ev.line("Filtering the log data using predicate");
        assert!(ev.state.lock().unwrap().attached);
        ev.line("screensharingd accept new screen sharing connection tcp IPv4");
        ev.line("screensharingd prevent new connection");
        ev.line("screensharingd closing connection - log authentication info");
        ev.line("ScreensharingAgent disconnect: (null)");
        ev.line("ScreensharingAgent SAgent_ViewerDisconnected_rpc 0");
        ev.line("screensharingd reset gMaxViewerConnection to -1");
        assert_eq!(ev.state.lock().unwrap().generation, 0);
        ev.line("ScreensharingAgent[1:2] SSAgent_DisconnectAllComplete_rpc called");
        ev.line("launchd[1:2] [system:] service inactive: com.apple.screensharing");
        assert_eq!(ev.state.lock().unwrap().generation, 2);
    }

    struct Shared(Arc<Events>);
    impl RecoveryEvents for Shared {
        fn generation(&self) -> u64 {
            self.0.state.lock().unwrap().generation
        }
        fn wait(&mut self, after: Option<u64>, _end: Instant) -> Result<()> {
            let st = self.0.state.lock().unwrap();
            match after {
                None => Ok(()),
                Some(g) if st.generation != g => Ok(()),
                Some(_) => bail!("timed out waiting for Screen Sharing"),
            }
        }
    }

    #[test]
    fn failed_attempts_do_not_trigger_their_own_retries() {
        let events = Arc::new(Events::default());
        let calls = Cell::new(0);
        let result: Result<()> = recover::<(), _, _>(
            Err(eof()),
            end(),
            || Ok(Shared(events.clone())),
            |_, _| {
                calls.set(calls.get() + 1);
                events.line("screensharingd accept new screen sharing connection tcp IPv4");
                events.line("screensharingd prevent new connection");
                events.line("screensharingd closing connection - log authentication info");
                events.line("ScreensharingAgent disconnect: (null)");
                Err(eof())
            },
            || Ok(()),
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn completion_during_attempt_triggers_next_attempt() {
        let events = Arc::new(Events::default());
        let calls = Cell::new(0);
        let result = recover::<(), _, _>(
            Err(eof()),
            end(),
            || Ok(Shared(events.clone())),
            |_, sent| {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    events.line("ScreensharingAgent SSAgent_DisconnectAllComplete_rpc called");
                    return Err(eof());
                }
                *sent = true;
                Ok(())
            },
            || Ok(()),
        );
        assert!(result.is_ok());
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn no_retry_after_sending_username() {
        use rsa::pkcs8::EncodePublicKey;
        let key = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap();
        let der = key.to_public_key().to_public_key_der().unwrap();
        let mut reply = vec![0u8; 2];
        reply.extend_from_slice(&(der.as_bytes().len() as u32).to_be_bytes());
        reply.extend_from_slice(der.as_bytes());
        let mut input = (reply.len() as u32).to_be_bytes().to_vec();
        input.extend_from_slice(&reply);

        for available in [false, true] {
            let calls = Cell::new(0);
            let writes = std::cell::RefCell::new(Vec::<u8>::new());
            let result: Result<()> = recover::<(), _, _>(
                Ok(()),
                end(),
                || Ok(FakeEvents::default()),
                |_, sent| {
                    calls.set(calls.get() + 1);
                    let data = if available { input.clone() } else { Vec::new() };
                    let mut reader = io::Cursor::new(data);
                    let mut writer = writes.borrow_mut();
                    auth::login_with(&mut reader, &mut *writer, "alice", b"password", &mut || {
                        *sent = true;
                        Ok(())
                    })
                    .map(|_| ())
                },
                || Ok(()),
            );
            assert!(result.is_err());
            if available {
                assert_eq!(calls.get(), 1, "username must not be sent twice");
                assert_eq!(writes.borrow().len(), 15 + 4 + 650);
            } else {
                assert_eq!(calls.get(), MAX_ATTEMPTS);
                assert_eq!(writes.borrow().len(), 15 * MAX_ATTEMPTS);
            }
        }
    }

    #[test]
    fn watcher_exits_when_producer_exits_or_client_disconnects() {
        for producer_exits in [true, false] {
            let producer = if producer_exits {
                "/bin/sh -c 'exit 0'"
            } else {
                "/bin/sh -c 'exec sleep 30'"
            };
            let command = watcher_command_with(producer);
            // Merge stderr into stdout so the test also detects a supervisor
            // that keeps any part of the SSH channel open.
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("exec 2>&1; {command}"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let mut data = Vec::new();
                let _ = io::Read::read_to_end(&mut BufReader::new(stdout), &mut data);
                let _ = tx.send(());
            });
            if !producer_exits {
                drop(child.stdin.take());
            }
            let closed = rx.recv_timeout(Duration::from_secs(5)).is_ok();
            if !closed {
                let _ = child.kill();
            }
            let status = child.wait().unwrap();
            drop(child.stdin.take());
            assert!(
                closed,
                "watcher did not exit (producer exits: {producer_exits})"
            );
            assert!(status.success());
        }
    }

    #[test]
    fn only_explicit_rejection_writes_lockout_marker() {
        let dir = std::env::temp_dir().join(format!(
            "frostlight-status-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("failed-test");
        fs::write(&path, "pending=1\n").unwrap();
        assert!(auth::check_security_result(0).is_ok());
        let mut errors = vec![
            eof(),
            anyhow::Error::new(io::Error::from(io::ErrorKind::ConnectionReset)),
            anyhow::Error::new(io::Error::from(io::ErrorKind::TimedOut)),
        ];
        for status in [2, 3, u32::MAX] {
            let e = auth::check_security_result(status).unwrap_err();
            assert!(!auth::is_transport_error(&e));
            errors.push(e);
        }
        for e in errors {
            record_error_at(&e, &path, || Ok("abc".into())).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), "pending=1\n");
        }
        let rejected = auth::check_security_result(1)
            .unwrap_err()
            .context("authenticating");
        record_error_at(&rejected, &path, || Ok("abc".into())).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .starts_with("credential_failed=")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expired_deadline_discards_successful_connection() {
        use std::cell::Cell;
        struct Track<'a>(&'a Cell<bool>);
        impl Drop for Track<'_> {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let dropped = Cell::new(false);
        let d = Deadline::start(Duration::from_secs(30));
        d.inner.lock().unwrap().expired = true;
        let result = finish_connection(&d, Ok(Track(&dropped)));
        assert!(result.is_err());
        assert!(dropped.get());

        let d = Arc::new(Deadline::default());
        d.inner.lock().unwrap().end = Some(Instant::now());
        assert!(!d.expired());
        assert!(finish_connection(&d, Ok(7)).is_err());

        let d = Deadline::start(Duration::from_secs(30));
        assert_eq!(finish_connection(&d, Ok(7)).unwrap(), 7);
    }

    #[test]
    fn deadline_kills_stalled_child() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let d = Deadline::start(Duration::from_millis(50));
        let reg = d.register(child.id());
        let status = child.wait().unwrap();
        drop(reg);
        assert!(!status.success());
        assert!(!d.finish());
    }

    #[test]
    fn rejection_marker_is_durable_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "frostlight-rejection-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("failed-test");
        write_rejection(&path, "abc").unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.starts_with("credential_failed="));
        assert!(content.contains("attempt=abc"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
