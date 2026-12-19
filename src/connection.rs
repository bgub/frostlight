use crate::settings::{Machine, valid};
use anyhow::{Result, bail, ensure};
use std::{
    io::Read,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn run_with_timeout(
    mut command: Command,
    inherit_stderr: bool,
    timeout: Duration,
) -> Result<Option<Output>> {
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    if inherit_stderr {
        command.stderr(Stdio::inherit());
    } else {
        command.stderr(Stdio::piped());
    }
    let mut child = command.spawn()?;
    let mut out_pipe = child.stdout.take().unwrap();
    let err_pipe = child.stderr.take();
    let out_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_reader = err_pipe.map(|mut pipe| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    Ok(status.map(|status| Output {
        status,
        stdout,
        stderr,
    }))
}

#[path = "manager/client.rs"]
pub(crate) mod client;

pub fn destination(s: &str) -> bool {
    let host = if let Some((user, host)) = s.split_once('@') {
        if !valid(user) || user.len() > 64 {
            return false;
        }
        host
    } else {
        s
    };
    host.len() <= 253
        && host
            .split('.')
            .all(|label| valid(label) && label.len() <= 63 && !label.ends_with('-'))
}

// Both the resident and independent workers must authenticate their own
// connection or use exactly the socket issued by this user's manager.
pub(crate) fn transport(host: &str, path: Option<&Path>, master: bool) -> Command {
    let mut ssh = Command::new("ssh");
    ssh.arg("-S").arg(path.unwrap_or(Path::new("none")));
    ssh.arg(if master {
        "-oControlMaster=yes"
    } else {
        "-oControlMaster=no"
    });
    ssh.args([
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
        "--",
        host,
    ]);
    ssh
}

pub(crate) const BRIDGE: &str =
    "exec ~/Applications/frostlight.app/Contents/MacOS/frostlight --bridge";

fn query_reply(bytes: Vec<u8>) -> Result<Vec<u8>> {
    if let Some(error) = bytes.strip_prefix(b"ERROR ") {
        bail!("{}", String::from_utf8_lossy(error).trim());
    }
    Ok(bytes)
}

impl Machine {
    // Only a missing manager reply permits fallback. A remote error is final.
    // Previews always use a separate channel, never the resident cache.
    pub fn query(&self, request: &str) -> Result<Vec<u8>> {
        ensure!(
            client::metadata(request) || request.starts_with("preview "),
            "Invalid frostlight query"
        );
        if let Some(reply) = self.managed_query(request) {
            return reply;
        }
        let ssh = self.ssh(request)?;
        // The CLI shows SSH diagnostics directly. The launcher needs one line.
        let out = run_with_timeout(ssh, request == "targets", Duration::from_secs(15))?;
        let Some(out) = out else {
            bail!("Mac did not respond within 15 seconds");
        };
        if request == "targets" {
            ensure!(out.status.success(), "Could not list Mac windows");
            std::str::from_utf8(&out.stdout)?;
            return query_reply(out.stdout);
        }
        ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("Check SSH and frostlight on the Mac")
        );
        query_reply(out.stdout)
    }

    pub fn managed_query(&self, request: &str) -> Option<Result<Vec<u8>>> {
        if self.settings.privacy || !client::metadata(request) {
            return None;
        }
        client::query(self, request).map(query_reply)
    }

    // Both peers check eligibility. The helper still requires explicit opt-in.
    pub(crate) fn allows_apple_session(&self) -> bool {
        cfg!(apple_session)
            && self.host == "mac-mini"
            && !self.settings.view_only
            && !self.settings.privacy
    }

    // Only the viewer can request sign-in. A lost reply must never cause
    // a second, direct attempt.
    #[allow(dead_code)]
    pub fn managed_ensure(&self, mirror: bool) -> Option<Result<bool>> {
        if !self.allows_apple_session() {
            return None;
        }
        client::ensure_apple(self, mirror)
    }

    #[allow(dead_code)]
    pub fn connection_lost(&self) {
        if !self.settings.privacy {
            client::lost(self)
        }
    }

    pub fn ssh(&self, request: &str) -> Result<Command> {
        self.stream_ssh(request, false, false)
    }

    pub fn stream_ssh(
        &self,
        request: &str,
        check_console: bool,
        reconnect: bool,
    ) -> Result<Command> {
        ensure!(destination(&self.host), "Invalid SSH destination");
        ensure!(
            request.split(' ').all(|s| valid(s) || s == "-1"),
            "Invalid frostlight request"
        );
        let guard = if check_console {
            ensure!(self.host == "mac-mini", "Invalid Apple session host");
            r#"test "$(~/.local/lib/frostlight/console --mirror-ready)" = READY || { echo 'FAIL2 locked Apple session unavailable'; exit 1; }; "#
        } else {
            ""
        };
        // A direct query is already a fallback. A retry must also be able
        // to escape a stalled pre-suspend master.
        let path = if reconnect
            || self.settings.privacy
            || request.ends_with(" private")
            || client::metadata(request)
        {
            None
        } else {
            client::path(self, request.starts_with("wire2 "))
        };
        let mut ssh = transport(&self.host, path.as_deref(), false);
        ssh.arg(format!("{guard}{BRIDGE} {request}"));
        Ok(ssh)
    }
}

#[test]
fn queries_preserve_binary_data_and_surface_host_errors() -> Result<()> {
    assert_eq!(query_reply(b"\x89PNG\0\xff".to_vec())?, b"\x89PNG\0\xff");
    let error = query_reply(b"ERROR permission denied\n".to_vec()).unwrap_err();
    assert_eq!(error.to_string(), "permission denied");
    let m = Machine::default();
    for request in ["resident", "wire2 view main", "test", "catalog\nstatus"] {
        assert_eq!(
            m.query(request).unwrap_err().to_string(),
            "Invalid frostlight query"
        );
    }
    Ok(())
}

#[test]
fn retries_and_unconfigured_hosts_open_an_independent_connection() -> Result<()> {
    let machine = Machine {
        host: "mac-mini".into(),
        ..Default::default()
    };
    for retry in [false, true] {
        let cmd = machine.stream_ssh("wire2 control window 7", false, retry)?;
        let args: Vec<_> = cmd.get_args().collect();
        assert!(args.windows(2).any(|a| a[0] == "-S" && a[1] == "none"));
        assert!(args.iter().any(|v| *v == "-oStrictHostKeyChecking=yes"));
    }
    Ok(())
}

#[test]
fn private_workers_are_independent_of_manager_lifetime() -> Result<()> {
    let mut m = Machine {
        id: "0123456789abcdef".into(),
        host: "mac-mini".into(),
        ..Default::default()
    };
    m.settings.privacy = true;
    assert!(!m.allows_apple_session());
    assert!(m.managed_query("targets").is_none());
    assert!(m.managed_ensure(true).is_none());
    for request in [
        "capabilities",
        "wire2 view mirror org.example.Pattern 20 private",
    ] {
        let ssh = m.ssh(request)?;
        let args: Vec<_> = ssh.get_args().collect();
        assert!(args.windows(2).any(|a| a[0] == "-S" && a[1] == "none"));
        assert!(args.contains(&std::ffi::OsStr::new("-oControlMaster=no")));
    }
    m.settings.privacy = false;
    m.settings.view_only = true;
    assert!(!m.allows_apple_session());
    m.settings.view_only = false;
    assert_eq!(m.allows_apple_session(), cfg!(apple_session));
    Ok(())
}

#[test]
fn destinations() {
    for s in ["mac", "work_mac", "name@host.example", "10.1.2.3"] {
        assert!(destination(s));
    }
    for s in [
        "",
        "-oProxyCommand=bad",
        "user@-o",
        "a@b@c",
        "host:22",
        "a b",
        "host\n",
        "a;true",
        "u:pw@h",
        "*",
        "a..b",
        "$(id)",
    ] {
        assert!(!destination(s));
    }
}

// Stable process boundary shared by the launcher and viewer. Selection is a
// separate action so a CHOOSE response cannot turn into another app launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchTarget<'a> {
    Desktop { virtual_display: bool },
    Window { id: u32, pid: i32 },
    Mirror(&'a str),
    Choose(&'a str),
}

#[derive(Clone, Copy)]
pub struct LaunchIntent<'a> {
    pub target: LaunchTarget<'a>,
    pub private: Option<bool>,
}

impl LaunchIntent<'_> {
    pub fn args(self, machine: &Machine) -> Vec<String> {
        use LaunchTarget::*;
        let args = match self.target {
            Desktop { virtual_display } => {
                let mut args = vec!["desktop".into()];
                if virtual_display {
                    args.push("--virtual".into());
                }
                if machine.settings.windowed {
                    args.push("--window".into());
                }
                args
            }
            Window { id, pid } => vec![
                "window".into(),
                id.to_string(),
                "--owner".into(),
                pid.to_string(),
            ],
            Mirror(bundle) => vec!["remote".into(), bundle.into()],
            Choose(bundle) => vec!["launcher".into(), "--choose".into(), bundle.into()],
        };
        machine.launch_args(args, self.private)
    }
}

impl Machine {
    pub fn launch_args(&self, mut args: Vec<String>, private: Option<bool>) -> Vec<String> {
        // Preserve an inherited private session across settings changes. A
        // new private default may still strengthen an ordinary launch.
        if let Some(private) = private.or(self.settings.privacy.then_some(true)) {
            args.push(if private { "--private" } else { "--no-private" }.into());
        }
        args.extend(["--machine".into(), self.selector()]);
        args
    }
}

#[test]
fn process_launch_contract() {
    use LaunchTarget::*;
    let mut m = Machine {
        id: "0123456789abcdef".into(),
        ..Default::default()
    };
    m.settings.windowed = true;
    let id = "id:0123456789abcdef";
    assert_eq!(
        m.launch_args(vec!["pick".into()], Some(true)),
        ["pick", "--private", "--machine", id]
    );
    let args = |target, private, m: &Machine| LaunchIntent { target, private }.args(m);
    assert_eq!(
        args(
            Desktop {
                virtual_display: true
            },
            None,
            &m
        ),
        ["desktop", "--virtual", "--window", "--machine", id]
    );
    m.settings.privacy = true;
    assert_eq!(
        args(Mirror("org.example.Mail"), None, &m),
        ["remote", "org.example.Mail", "--private", "--machine", id]
    );
    assert_eq!(
        args(Choose("org.example.Mail"), Some(false), &m),
        [
            "launcher",
            "--choose",
            "org.example.Mail",
            "--no-private",
            "--machine",
            id
        ]
    );
    assert_eq!(
        args(Window { id: 42, pid: 77 }, None, &m),
        [
            "window",
            "42",
            "--owner",
            "77",
            "--private",
            "--machine",
            id
        ]
    );
}
