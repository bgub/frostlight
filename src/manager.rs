//! User-scoped control socket. The listener never waits for the Mac.
mod apple;
mod resident;
#[cfg(test)]
mod tests;

use crate::{
    clock::boottime as now,
    connection::client::{self, Request},
    settings::{Machine, Machines},
};
use anyhow::{Context, Result, bail, ensure};
use apple::Ensure;
use resident::Link;
use std::{
    collections::HashMap,
    env, fs,
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread::{self, JoinHandle},
    time::Duration,
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn terminate(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

// Keep the child in the foreground and own its process group, including
// ProxyCommand helpers. No ControlPersist daemon to outlive this manager.
struct Process(Child);
impl Process {
    fn spawn(cmd: &mut Command) -> Result<Self> {
        cmd.stderr(Stdio::null()).process_group(0);
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id();
            // SAFETY: only async-signal-safe syscalls after fork.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                        || libc::getppid() != parent as i32
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        Ok(Self(cmd.spawn()?))
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            unsafe {
                libc::kill(-(self.0.id() as i32), libc::SIGKILL);
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn reply(mut socket: UnixStream, kind: u8, data: &[u8]) {
    if data.len() <= client::MAX
        && socket.write_all(&[kind]).is_ok()
        && socket.write_all(&(data.len() as u32).to_be_bytes()).is_ok()
    {
        let _ = socket.write_all(data);
    }
}

// Wait for a whole, bounded local request without blocking other clients or
// the helper on a client that has connected but not finished writing.
struct Pending {
    socket: UnixStream,
    deadline: Duration,
    line: Vec<u8>,
}

impl Pending {
    fn new(socket: UnixStream) -> Result<Self> {
        client::check_peer(&socket)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            deadline: now() + Duration::from_secs(1),
            line: Vec::new(),
        })
    }

    fn read(&mut self) -> Result<Option<Request>> {
        let mut buf = [0; 1024];
        let n = self.socket.read(&mut buf)?;
        ensure!(
            n > 0 && self.line.len() + n <= buf.len(),
            "Invalid manager request"
        );
        self.line.extend_from_slice(&buf[..n]);
        if !self.line.ends_with(b"\n") {
            return Ok(None);
        }
        self.socket.set_nonblocking(false)?;
        self.socket
            .set_write_timeout(Some(Duration::from_secs(2)))?;
        Ok(Some(serde_json::from_slice(&self.line)?))
    }
}

fn readable(socket: &impl AsRawFd) -> libc::pollfd {
    libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

#[derive(Default)]
struct Manager {
    saved: Machines,
    links: HashMap<String, Link>,
    apple: Option<Ensure>,
    status: Vec<JoinHandle<()>>,
}

fn link<'a>(
    links: &'a mut HashMap<String, Link>,
    machine: &Machine,
    dir: &Path,
) -> Result<&'a Link> {
    if !links.contains_key(&machine.id) {
        ensure!(links.len() < 16, "Too many active Macs");
        let link = Link::new(machine.host.clone(), dir.into())?;
        links.insert(machine.id.clone(), link);
    }
    Ok(&links[&machine.id])
}

fn reconnect_targets<'a>(saved: &'a Machines, id: &str) -> Result<&'a [Machine]> {
    if id.is_empty() {
        ensure!(!saved.machines.is_empty(), "Unknown Mac");
        Ok(&saved.machines)
    } else {
        Ok(std::slice::from_ref(
            saved.by_id(id).context("Unknown Mac")?,
        ))
    }
}

impl Manager {
    fn refresh(&mut self) -> Result<()> {
        // On a malformed or unreadable config, retire every connection.
        let next = Machines::load().inspect_err(|_| {
            self.links.clear();
            self.saved = Machines::default();
        })?;
        if next != self.saved {
            self.links.retain(|id, link| {
                let (Some(old), Some(new)) = (self.saved.by_id(id), next.by_id(id)) else {
                    return false;
                };
                if old.host != new.host {
                    return false;
                }
                if old.settings != new.settings {
                    link.send("invalidate", None);
                }
                true
            });
            self.saved = next;
        }
        Ok(())
    }

    fn summary(&mut self, socket: UnixStream) -> Result<()> {
        self.status.retain(|task| !task.is_finished());
        ensure!(self.status.len() < 4, "Busy");
        let rows: Vec<_> = self
            .saved
            .machines
            .iter()
            .map(|m| {
                let state = self.links.get(&m.id).map_or("idle", Link::state);
                (m.id.clone(), m.host.clone(), state)
            })
            .collect();
        self.status.push(thread::Builder::new().spawn(move || {
            let machines: Vec<_> = rows
                .into_iter()
                .map(|(id, host, state)| {
                    let apple = if host == "mac-mini" {
                        apple::status()
                    } else {
                        "disabled"
                    };
                    serde_json::json!({ "id": id, "host": host, "state": state, "apple": apple })
                })
                .collect();
            let json = serde_json::json!({"machines":machines});
            reply(socket, b'+', json.to_string().as_bytes());
        })?);
        Ok(())
    }

    fn handle(&mut self, socket: UnixStream, dir: &Path, request: Request) -> Result<()> {
        let Request { op, id, host } = request;
        if op == "stop" {
            STOP.store(true, Ordering::Relaxed);
            reply(socket, b'+', &[]);
            return Ok(());
        }
        self.refresh()?;
        if op == "summary" {
            return self.summary(socket);
        }
        if op == "reconnect" {
            for m in reconnect_targets(&self.saved, &id)? {
                link(&mut self.links, m, dir)?.send("reconnect", None);
            }
            reply(socket, b'+', &[]);
            return Ok(());
        }
        let m = self.saved.matching(&id, &host).context("Unknown Mac")?;
        match op.as_str() {
            "ensure" | "mirror" if m.allows_apple_session() => {
                Ensure::join(&mut self.apple, socket, op == "mirror")?;
                // Overlap SSH setup with an explicit sign-in.
                let _ = link(&mut self.links, m, dir);
            }
            "lost" => {
                if let Some(link) = self.links.get(&id) {
                    link.send("lost", None);
                }
                reply(socket, b'+', &[]);
            }
            "path" | "stream" => link(&mut self.links, m, dir)?.send(op, Some(socket)),
            _ if client::metadata(&op) && !m.settings.privacy => {
                link(&mut self.links, m, dir)?.send(op, Some(socket));
            }
            _ => reply(socket, b'-', &[]),
        }
        Ok(())
    }

    fn maintain(&mut self) {
        if Ensure::poll(&mut self.apple) {
            for m in &self.saved.machines {
                if m.host == "mac-mini"
                    && let Some(link) = self.links.get(&m.id)
                {
                    link.send("invalidate", None);
                }
            }
        }
    }
}

struct Endpoint(PathBuf);
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn tray() -> Option<Process> {
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
    #[cfg(target_os = "linux")]
    {
        if env::var_os("WAYLAND_DISPLAY").is_none() && env::var_os("DISPLAY").is_none() {
            return None;
        }
        let exe = env::current_exe().ok()?.with_file_name("frostlight-tray");
        Process::spawn(Command::new(exe).stdin(Stdio::null()).stdout(Stdio::null())).ok()
    }
}

fn setup_dir(dir: &Path) -> Result<()> {
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    // Older metric writers created this directory with the default umask.
    // Tighten only an owned, non-writable-by-others directory, by fd.
    let fd = fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    let m = fd.metadata()?;
    ensure!(
        m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o022 == 0,
        "Unsafe manager directory"
    );
    if m.mode() & 0o077 != 0 {
        fd.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    client::private_dir(dir)
}

fn serve() -> Result<()> {
    let dir = client::directory()?;
    setup_dir(&dir)?;
    let owner = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(dir.join("manager.lock"))?;
    owner.try_lock().context("Manager already running")?;
    let path = dir.join("manager.sock");
    if path.symlink_metadata().is_ok() {
        client::socket_file(&path)?;
        fs::remove_file(&path)?;
    }
    unsafe {
        libc::umask(0o077);
        libc::signal(libc::SIGTERM, terminate as *const () as _);
        libc::signal(libc::SIGINT, terminate as *const () as _);
    }
    let listener = UnixListener::bind(&path)?;
    let _endpoint = Endpoint(path);
    listener.set_nonblocking(true)?;
    let mut tray = tray();
    let mut manager = Manager::default();
    let mut refresh = Duration::ZERO;
    let mut pending: Vec<Pending> = vec![];
    let mut fds = Vec::with_capacity(33);
    while !STOP.load(Ordering::Relaxed) {
        if now() >= refresh {
            let _ = manager.refresh();
            refresh = now() + Duration::from_secs(1);
            if let Some(child) = &mut tray
                && !matches!(child.0.try_wait(), Ok(None))
            {
                tray = None;
            }
        }
        fds.clear();
        fds.push(readable(&listener));
        fds.extend(pending.iter().map(|p| readable(&p.socket)));
        let timeout = if manager.apple.is_some() { 5 } else { 250 };
        // SAFETY: fds is contiguous and lives until poll returns.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) } < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        manager.maintain();
        for i in (0..pending.len()).rev() {
            if now() >= pending[i].deadline {
                pending.swap_remove(i);
            } else if fds[i + 1].revents != 0 {
                let request = pending[i].read();
                if matches!(request, Ok(None)) {
                    continue;
                }
                let client = pending.swap_remove(i);
                if let Ok(Some(request)) = request {
                    let _ = manager.handle(client.socket, &dir, request);
                }
            }
        }
        if fds[0].revents != 0
            && let Ok((socket, _)) = listener.accept()
            && pending.len() < 32
            && let Ok(client) = Pending::new(socket)
        {
            pending.push(client);
        }
    }
    for task in manager.status.drain(..) {
        let _ = task.join();
    }
    Ok(())
}

pub fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(2).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let (op, id) = match args.as_slice() {
        ["serve"] => return serve(),
        ["status", "--json"] | ["status"] => ("summary", ""),
        ["stop"] => ("stop", ""),
        ["reconnect"] => ("reconnect", ""),
        ["reconnect", "--machine", id] if !id.is_empty() && *id != "id:" => {
            ("reconnect", id.strip_prefix("id:").unwrap_or(id))
        }
        _ => bail!(
            "Usage: frostlight manager serve | status --json | reconnect [--machine ID] | stop"
        ),
    };
    if op == "reconnect" {
        ensure!(client::enabled(), "Manager disabled");
        reconnect_targets(&Machines::load()?, id)?;
    }
    let socket = client::open(|| op == "reconnect").context("Frostlight manager is not running")?;
    let request = Request {
        op: op.into(),
        id: id.into(),
        host: String::new(),
    };
    let bytes = client::exchange(socket, &request, Duration::from_secs(3))?
        .context("Manager unavailable")?;
    if op == "summary" {
        println!("{}", std::str::from_utf8(&bytes)?);
    }
    Ok(())
}
