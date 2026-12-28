use anyhow::{Context, Result, ensure};
use frostlight_session::connection::destination;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// Checks without consuming bytes whether `fd` is still open and idle
/// (no unsolicited data and no EOF/HUP/error).
pub fn fd_idle(fd: RawFd) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` points to a valid `libc::pollfd` for 1 descriptor.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return false;
        }
        return rc == 0 && pfd.revents == 0;
    }
}

/// Authenticated SSH stdio tunnel to `127.0.0.1:5900` on the target Mac.
pub struct Tunnel {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    registration: Option<crate::reconnect::Registration>,
}

/// Keeps the underlying SSH tunnel child process alive and cleans it up on Drop.
pub struct TunnelGuard {
    child: Child,
    registration: Option<crate::reconnect::Registration>,
}

impl Tunnel {
    pub fn open(host: &str) -> Result<Self> {
        ensure!(destination(host), "invalid SSH destination");
        let mut ssh = tunnel_command(host);
        let mut child = ssh
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("spawning SSH tunnel to Mac Screen Sharing")?;
        let stdin = child.stdin.take().context("missing SSH tunnel stdin")?;
        let stdout = child.stdout.take().context("missing SSH tunnel stdout")?;
        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            stdout: Some(stdout),
            registration: None,
        })
    }

    pub fn set_deadline(&mut self, deadline: &std::sync::Arc<crate::reconnect::Deadline>) {
        self.registration = None;
        if let Some(child) = self.child.as_ref() {
            self.registration = Some(deadline.register(child.id()));
        }
    }

    pub fn io_mut(&mut self) -> (&mut ChildStdout, &mut ChildStdin) {
        (
            self.stdout.as_mut().expect("tunnel stdout present"),
            self.stdin.as_mut().expect("tunnel stdin present"),
        )
    }

    /// Returns true if the warmed tunnel is still alive and has no unsolicited bytes or EOF.
    pub fn waiting(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        if self.registration.is_some() {
            // Keep the child unreaped so the deadline cannot signal a reused PID.
            // SAFETY: info is a valid output structure and the child belongs to us.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    child.id() as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc != 0 || unsafe { info.si_pid() } != 0 {
                return false;
            }
        } else if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            return false;
        }
        self.stdout
            .as_ref()
            .is_some_and(|out| fd_idle(out.as_raw_fd()))
    }

    pub fn split(mut self) -> (TunnelGuard, ChildStdout, ChildStdin) {
        let stdout = self.stdout.take().expect("tunnel stdout present");
        let stdin = self.stdin.take().expect("tunnel stdin present");
        let child = self.child.take().expect("tunnel child present");
        let registration = self.registration.take();
        (
            TunnelGuard {
                child,
                registration,
            },
            stdout,
            stdin,
        )
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.registration = None;
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        self.registration = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn tunnel_command(host: &str) -> Command {
    let mut ssh = Command::new("ssh");
    ssh.args([
        "-S",
        "none",
        "-oControlMaster=no",
        "-T",
        "-oControlPersist=no",
        "-oForkAfterAuthentication=no",
        "-oBatchMode=yes",
        "-oForwardAgent=no",
        "-oForwardX11=no",
        "-oConnectTimeout=6",
        "-oServerAliveInterval=5",
        "-oServerAliveCountMax=2",
        "-oStrictHostKeyChecking=yes",
        "-oClearAllForwardings=yes",
        "-W",
        "127.0.0.1:5900",
        "--",
        host,
    ]);
    ssh
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn waiting_idle_detects_open_data_and_eof() -> Result<()> {
        let (a, mut b) = UnixStream::pair()?;
        assert!(fd_idle(a.as_raw_fd()));

        b.write_all(b"x")?;
        assert!(!fd_idle(a.as_raw_fd()));

        let (c, d) = UnixStream::pair()?;
        assert!(fd_idle(c.as_raw_fd()));
        drop(d);
        assert!(!fd_idle(c.as_raw_fd()));
        Ok(())
    }

    #[test]
    fn tunnel_command_uses_strict_ssh_options() {
        let cmd = tunnel_command("mac-mini");
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        assert!(args.contains(&"-oStrictHostKeyChecking=yes".into()));
        assert!(args.contains(&"-oBatchMode=yes".into()));
        assert!(args.contains(&"-oForwardAgent=no".into()));
        assert!(args.contains(&"-oClearAllForwardings=yes".into()));
        let w_pos = args.iter().position(|a| a == "-W").unwrap();
        let sep_pos = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[w_pos + 1], "127.0.0.1:5900");
        assert!(w_pos < sep_pos);
        assert_eq!(args[sep_pos + 1], "mac-mini");
    }
}
