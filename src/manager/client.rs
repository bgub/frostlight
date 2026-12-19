//! Small Linux IPC client shared by the viewer and GPUI launcher.
use crate::settings::{Machine, Machines};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    env,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const MAX: usize = 32 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub op: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub host: String,
}

pub fn metadata(op: &str) -> bool {
    matches!(op, "catalog" | "targets" | "status")
}

pub fn private_dir(path: &Path) -> Result<()> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o077 == 0,
        "Unsafe Frostlight runtime directory"
    );
    Ok(())
}

pub fn directory() -> Result<PathBuf> {
    let root = crate::settings::runtime_dir()?;
    // ssh expands tokens in ControlPath even when specified with -S.
    ensure!(
        root.is_absolute()
            && root.canonicalize()? == root
            && !root
                .to_str()
                .context("Invalid runtime directory")?
                .contains(['%', '$', '\n', '\r']),
        "Invalid runtime directory"
    );
    private_dir(&root)?;
    Ok(root.join("frostlight"))
}

pub fn socket_file(path: &Path) -> Result<u64> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.file_type().is_socket() && m.uid() == unsafe { libc::geteuid() },
        "Invalid Frostlight socket"
    );
    Ok(m.ino())
}

pub fn check_peer(socket: &UnixStream) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = size_of_val(&cred) as libc::socklen_t;
        // SAFETY: the kernel writes at most len bytes to the supplied ucred.
        let rc = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &mut len,
            )
        };
        ensure!(
            rc == 0 && len as usize == size_of_val(&cred) && cred.uid == unsafe { libc::geteuid() },
            "Wrong Frostlight peer"
        );
    }
    #[cfg(target_os = "macos")]
    {
        let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
        let rc = unsafe { libc::getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) };
        ensure!(
            rc == 0 && uid == unsafe { libc::geteuid() },
            "Wrong Frostlight peer"
        );
    }
    Ok(())
}

// A full Unix listen backlog can otherwise block even a recovery hint.
fn connect(dir: &Path) -> Result<UnixStream> {
    let path = dir.join("manager.sock");
    socket_file(&path)?;
    private_dir(dir)?;
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as _;
    ensure!(bytes.len() < addr.sun_path.len(), "Manager path too long");
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as _;
    }
    // SAFETY: fresh fd transferred once, sockaddr_un is initialized and NUL terminated.
    let socket = unsafe {
        #[cfg(target_os = "linux")]
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        );
        #[cfg(target_os = "macos")]
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let socket = UnixStream::from_raw_fd(fd);
        #[cfg(target_os = "macos")]
        {
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error().into());
            }
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        if libc::connect(fd, (&raw const addr).cast(), size_of_val(&addr) as _) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        socket
    };
    check_peer(&socket)?;
    Ok(socket)
}

fn start(dir: &Path) -> Result<UnixStream> {
    let home = PathBuf::from(env::var_os("HOME").context("Missing HOME")?);
    let installed = home.join(".local/lib/frostlight");
    ensure!(
        env::current_exe()?.parent() == Some(installed.as_path()),
        "Manager is not installed"
    );
    let start = Instant::now();
    #[cfg(target_os = "linux")]
    {
        let mut ctl = Command::new("systemctl")
            .args([
                "--user",
                "start",
                "--no-block",
                "frostlight-manager.service",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut done = false;
        while start.elapsed() < Duration::from_millis(500) {
            if !done && let Ok(Some(exit)) = ctl.try_wait() {
                ensure!(exit.success(), "Cannot start manager");
                done = true;
            }
            if done && let Ok(socket) = connect(dir) {
                return Ok(socket);
            }
            thread::sleep(Duration::from_millis(10));
        }
        if !done {
            let _ = ctl.kill();
            let _ = ctl.wait();
        }
        bail!("Manager startup timed out")
    }
    #[cfg(target_os = "macos")]
    {
        // Only start the manager if the user opted in to the launchd agent.
        // Never spawn an unsupervised setsid daemon with live ControlMaster sockets.
        let plist = home.join("Library/LaunchAgents/com.bgub.frostlight.manager.plist");
        ensure!(plist.is_file(), "Manager launch agent is not installed");
        let target = format!("gui/{}/com.bgub.frostlight.manager", unsafe {
            libc::geteuid()
        });
        let mut ctl = Command::new("launchctl")
            .args(["kickstart", &target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut done = false;
        while start.elapsed() < Duration::from_millis(500) {
            if !done && let Ok(Some(exit)) = ctl.try_wait() {
                ensure!(exit.success(), "Cannot start manager");
                done = true;
            }
            if done && let Ok(socket) = connect(dir) {
                return Ok(socket);
            }
            thread::sleep(Duration::from_millis(10));
        }
        if !done {
            let _ = ctl.kill();
            let _ = ctl.wait();
        }
        bail!("Manager startup timed out")
    }
}

// Probe first, including on non-systemd desktops with a foreground manager.
// Only an absent or stale socket justifies checking whether we can autostart.
pub fn open(autostart: impl FnOnce() -> bool) -> Result<UnixStream> {
    let dir = directory()?;
    match connect(&dir) {
        Err(e)
            if e.downcast_ref::<io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                )
            }) && autostart() =>
        {
            start(&dir)
        }
        other => other,
    }
}

pub fn enabled() -> bool {
    env::var_os("FROSTLIGHT_MANAGER").as_deref() != Some("0".as_ref())
}

impl Request {
    fn for_machine(machine: &Machine, op: &str) -> Self {
        Self {
            op: op.into(),
            id: machine.id.clone(),
            host: machine.host.clone(),
        }
    }

    fn line(&self) -> Result<Vec<u8>> {
        let mut line = serde_json::to_vec(self)?;
        line.push(b'\n');
        Ok(line)
    }
}

fn prepare(machine: &Machine, op: &str) -> Option<(UnixStream, Request)> {
    if !enabled() || machine.id.is_empty() || !super::destination(&machine.host) {
        return None;
    }
    let socket = open(|| {
        Machines::load().is_ok_and(|saved| saved.matching(&machine.id, &machine.host).is_some())
    })
    .ok()?;
    Some((socket, Request::for_machine(machine, op)))
}

pub fn exchange(
    mut socket: UnixStream,
    request: &Request,
    timeout: Duration,
) -> Result<Option<Vec<u8>>> {
    socket.set_nonblocking(false)?;
    socket.set_write_timeout(Some(Duration::from_millis(250)))?;
    socket.write_all(&request.line()?)?;
    let deadline = Instant::now() + timeout;
    let mut read = |mut buf: &mut [u8]| -> Result<()> {
        while !buf.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(!remaining.is_zero(), "Manager timed out");
            let mut pfd = libc::pollfd {
                fd: socket.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = remaining.as_millis().min(i32::MAX as u128).max(1) as libc::c_int;
            let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
            if rc == 0 {
                bail!("Manager timed out");
            }
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err.into());
            }
            let n = socket.read(buf)?;
            ensure!(n > 0, "Manager disconnected");
            buf = &mut buf[n..];
        }
        Ok(())
    };
    let mut header = [0; 5];
    read(&mut header)?;
    let size = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
    ensure!(size <= MAX, "Oversized manager reply");
    let mut data = vec![0; size];
    read(&mut data)?;
    match header[0] {
        b'+' => Ok(Some(data)),
        b'-' if size == 0 => Ok(None),
        b'!' => bail!("{}", String::from_utf8_lossy(&data).trim()),
        _ => bail!("Unknown manager reply"),
    }
}

pub fn query(m: &Machine, op: &str) -> Option<Vec<u8>> {
    let (socket, request) = prepare(m, op)?;
    exchange(socket, &request, Duration::from_secs(15)).ok()?
}

pub fn ensure_apple(m: &Machine, mirror: bool) -> Option<Result<bool>> {
    let (socket, request) = prepare(m, if mirror { "mirror" } else { "ensure" })?;
    // After dispatch even a broken socket is a final result, never a retry.
    Some(
        exchange(socket, &request, Duration::from_secs(345)).and_then(|reply| {
            match reply.as_deref() {
                Some(b"CHECK_CONSOLE\n") => Ok(true),
                Some(b"") => Ok(false),
                _ => bail!("Apple session unavailable"),
            }
        }),
    )
}

pub fn path(m: &Machine, stream: bool) -> Option<PathBuf> {
    let (socket, request) = prepare(m, if stream { "stream" } else { "path" })?;
    let bytes = exchange(socket, &request, Duration::from_millis(450)).ok()??;
    // The manager returns only a random directory name, never an arbitrary path.
    let name = std::str::from_utf8(&bytes).ok()?;
    if !name.starts_with('m') || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let dir = directory().ok()?.join(name);
    private_dir(&dir).ok()?;
    let path = dir.join("s");
    socket_file(&path).ok()?;
    Some(path)
}

pub fn lost(m: &Machine) {
    if enabled()
        && !m.id.is_empty()
        && let Ok(mut socket) = open(|| false)
        && let Ok(line) = Request::for_machine(m, "lost").line()
    {
        let _ = socket.write(&line);
    }
}
