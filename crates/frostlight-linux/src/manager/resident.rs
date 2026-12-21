//! One worker serializes a Mac's resident protocol, heartbeat and cache.
//! Stream bytes always use separate ssh processes and SSH channels.
use super::{Process, now, reply};
use crate::connection::{BRIDGE, client, transport};
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const SECOND: Duration = Duration::from_secs(1);
const HEARTBEAT: Duration = Duration::from_secs(10);
const BANNER: &[u8] = b"FROSTLIGHT-RESIDENT 1\n";
const CACHE_LIMIT: usize = 8 * 1024 * 1024;

// Reconnect must be able to interrupt a blocked metadata read, even if
// the bounded job queue is full. The queued job also wakes an idle worker.
#[derive(Default)]
struct Signals {
    stop: AtomicBool,
    reconnect: AtomicBool,
}

impl Signals {
    fn check(&self, deadline: Duration) -> Result<()> {
        ensure!(
            !self.stop.load(Ordering::Relaxed) && !self.reconnect.load(Ordering::Relaxed),
            "Resident interrupted"
        );
        ensure!(now() < deadline, "Resident timed out");
        Ok(())
    }
}

const STATE_CONNECTING: u8 = 0;
const STATE_CONNECTED: u8 = 1;
const STATE_IDLE: u8 = 2;
const STATE_OFFLINE: u8 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Op {
    #[default]
    Tick,
    Stop,
    Reconnect,
    Invalidate,
    Lost,
    Path,
    Stream,
    Status,
    Targets,
    Catalog,
}

impl Op {
    pub(super) fn from_request(s: &str) -> Option<Self> {
        match s {
            "lost" => Some(Self::Lost),
            "path" => Some(Self::Path),
            "stream" => Some(Self::Stream),
            "status" => Some(Self::Status),
            "targets" => Some(Self::Targets),
            "catalog" => Some(Self::Catalog),
            _ => None,
        }
    }
    pub(super) fn is_metadata(self) -> bool {
        matches!(self, Self::Status | Self::Targets | Self::Catalog)
    }
    fn wire(self) -> Option<&'static str> {
        match self {
            Self::Status => Some("status"),
            Self::Targets => Some("targets"),
            Self::Catalog => Some("catalog"),
            _ => None,
        }
    }
}

struct Master {
    child: Process,
    socket: UnixStream,
    dir: tempfile::TempDir,
    inode: u64,
    verified: Duration,
    cache: HashMap<Op, (Duration, Vec<u8>)>,
}

// Socket timeouts alone don't bound a peer that trickles a partial frame.
// CLOCK_BOOTTIME counts suspend time, unlike Instant on Linux.
fn read(
    socket: &mut UnixStream,
    mut bytes: &mut [u8],
    deadline: Duration,
    signals: &Signals,
) -> Result<()> {
    while !bytes.is_empty() {
        signals.check(deadline)?;
        match socket.read(bytes) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(n) => bytes = &mut bytes[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.into()),
        }
    }
    // A read started before suspend can return the last bytes after its deadline.
    signals.check(deadline)
}

impl Master {
    // A bridge that returns an ordinary command failure before the greeting
    // predates resident support. ssh transport errors use exit code 255.
    fn connect(host: &str, root: &Path, signals: &Signals) -> Result<Option<Self>> {
        let dir = tempfile::Builder::new()
            .prefix("m")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(root)?;
        let path = dir.path().join("s");
        // OpenSSH publishes ControlPath via a temporary random suffix.
        ensure!(path.as_os_str().len() + 17 < 108, "ControlPath too long");
        let (mut socket, remote) = UnixStream::pair()?;
        socket.set_read_timeout(Some(Duration::from_millis(150)))?;
        socket.set_write_timeout(Some(SECOND))?;
        let mut child = Process::spawn(
            transport(host, Some(&path), true)
                .arg(format!("{BRIDGE} resident"))
                .stdin(Stdio::from(OwnedFd::from(remote.try_clone()?)))
                .stdout(Stdio::from(OwnedFd::from(remote))),
        )?;
        let mut banner = [0; BANNER.len()];
        if let Err(e) = read(&mut socket, &mut banner, now() + 7 * SECOND, signals) {
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::UnexpectedEof)
            {
                for _ in 0..10 {
                    if let Some(status) = child.0.try_wait()? {
                        if status.code().is_some_and(|code| code != 255) {
                            return Ok(None);
                        }
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
            return Err(e);
        }
        if banner != BANNER {
            return Ok(None);
        }
        let inode = client::socket_file(&path)?;
        let mut master = Self {
            child,
            socket,
            dir,
            inode,
            verified: Duration::ZERO,
            cache: HashMap::new(),
        };
        master.ping(signals)?;
        Ok(Some(master))
    }

    fn request(&mut self, op: &str, signals: &Signals) -> Result<Vec<u8>> {
        ensure!(
            client::metadata(op) || op == "ping",
            "Invalid resident query"
        );
        let ping = op == "ping";
        let deadline = now() + if ping { 3 } else { 12 } * SECOND;
        writeln!(self.socket, "{op}")?;
        let mut header = [0; 4];
        read(&mut self.socket, &mut header, deadline, signals)?;
        let size = u32::from_be_bytes(header) as usize;
        ensure!(
            size <= client::MAX && (!ping || size == 5),
            "Invalid resident frame"
        );
        let mut bytes = vec![0; size];
        read(&mut self.socket, &mut bytes, deadline, signals)?;
        self.verified = now();
        Ok(bytes)
    }

    fn ping(&mut self, signals: &Signals) -> Result<()> {
        ensure!(
            self.request("ping", signals)? == b"PONG\n",
            "Resident ping failed"
        );
        Ok(())
    }

    fn check(&mut self, op: Op, signals: &Signals) -> Result<()> {
        let path = self.dir.path().join("s");
        ensure!(
            self.child.0.try_wait()?.is_none() && client::socket_file(&path)? == self.inode,
            "Master exited or replaced"
        );
        let age = now().saturating_sub(self.verified);
        if age >= HEARTBEAT
            || op == Op::Lost
            || (matches!(op, Op::Path | Op::Stream) && age >= SECOND)
        {
            self.ping(signals)?;
        }
        Ok(())
    }

    fn respond(&mut self, op: Op, socket: UnixStream, signals: &Signals) -> Result<()> {
        if matches!(op, Op::Stream | Op::Path) {
            let name = self.dir.path().file_name().unwrap().as_encoded_bytes();
            reply(socket, b'+', name);
        } else if let Some((_, bytes)) = self.cache.get(&op) {
            reply(socket, b'+', bytes);
        } else if let Some(wire) = op.wire() {
            let bytes = self.request(wire, signals)?;
            reply(socket, b'+', &bytes);
            if !bytes.starts_with(b"ERROR ") && bytes.len() <= CACHE_LIMIT {
                let ttl = if op == Op::Catalog {
                    SECOND
                } else {
                    SECOND / 2
                };
                if self.cache.values().map(|(_, b)| b.len()).sum::<usize>() + bytes.len()
                    > CACHE_LIMIT
                {
                    self.cache.clear();
                }
                self.cache.insert(op, (self.verified + ttl, bytes));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Job {
    op: Op,
    socket: Option<UnixStream>,
}

pub struct Link {
    tx: SyncSender<Job>,
    state: Arc<AtomicU8>,
    signals: Arc<Signals>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    pub fn new(host: String, dir: PathBuf) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(24);
        let state = Arc::new(AtomicU8::new(STATE_CONNECTING));
        let signals = Arc::<Signals>::default();
        let (s, cancel) = (state.clone(), signals.clone());
        let worker = thread::Builder::new().spawn(move || run(&host, &dir, &s, &cancel, rx))?;
        Ok(Self {
            tx,
            state,
            signals,
            thread: Some(worker),
        })
    }
    pub fn state(&self) -> &'static str {
        match self.state.load(Ordering::Relaxed) {
            STATE_CONNECTING => "connecting",
            STATE_CONNECTED => "connected",
            STATE_IDLE => "idle",
            _ => "offline",
        }
    }
    pub fn send(&self, op: Op, socket: Option<UnixStream>) {
        if op == Op::Reconnect {
            self.signals.reconnect.store(true, Ordering::Relaxed);
        }
        if let Err(mpsc::TrySendError::Full(err) | mpsc::TrySendError::Disconnected(err)) =
            self.tx.try_send(Job { op, socket })
            && let Some(socket) = err.socket
        {
            reply(socket, b'-', &[]);
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.signals.stop.store(true, Ordering::Relaxed);
        self.send(Op::Stop, None);
        let _ = self.thread.take().unwrap().join();
    }
}

fn run(host: &str, root: &Path, state: &AtomicU8, signals: &Signals, rx: Receiver<Job>) {
    let mut master: Option<Master> = None;
    let mut retry = Some(Duration::ZERO);
    let mut delay = SECOND;
    while !signals.stop.load(Ordering::Relaxed) {
        let Job { op, socket } = rx
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or_default();
        if signals.stop.load(Ordering::Relaxed) {
            break;
        }
        if signals.reconnect.swap(false, Ordering::Relaxed) {
            master = None;
            retry = Some(Duration::ZERO);
            delay = SECOND;
        }
        if master.is_none() && retry.is_some_and(|at| now() >= at) {
            state.store(STATE_CONNECTING, Ordering::Relaxed);
            match Master::connect(host, root, signals) {
                Ok(Some(m)) => {
                    master = Some(m);
                    state.store(STATE_CONNECTED, Ordering::Relaxed);
                    delay = SECOND;
                }
                Ok(None) => {
                    retry = None;
                    state.store(STATE_IDLE, Ordering::Relaxed);
                }
                Err(_) => {
                    retry = Some(now() + delay);
                    delay = (delay * 2).min(60 * SECOND);
                    state.store(STATE_OFFLINE, Ordering::Relaxed);
                }
            }
        }
        let Some(m) = master.as_mut() else {
            if let Some(socket) = socket {
                reply(socket, b'-', &[]);
            }
            continue;
        };
        if matches!(op, Op::Stream | Op::Lost | Op::Invalidate) {
            m.cache.clear();
        }
        let healthy = m.check(op, signals).and_then(|_| {
            m.cache.retain(|_, (until, _)| *until > now());
            if let Some(socket) = socket {
                m.respond(op, socket, signals)?;
            }
            Ok(())
        });
        if healthy.is_err() {
            master = None;
            retry = Some(now() + SECOND);
            state.store(STATE_OFFLINE, Ordering::Relaxed);
        }
    }
}
