use crate::auth::{validate_password_bytes, validate_user};
use anyhow::{Context, Result, bail, ensure};
use std::env;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;
use zeroize::Zeroizing;

const PROMPT_TIMEOUT: Duration = Duration::from_secs(240);

/// Reads a 2-byte big-endian length-prefixed password from `reader` into a
/// zeroizing buffer and validates its length (1..=256) and printable ASCII range.
pub fn read_framed_password<R: Read>(reader: &mut R) -> Result<Zeroizing<Vec<u8>>> {
    let mut len_buf = [0u8; 2];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => bail!("Unlock cancelled"),
        Err(e) => return Err(e).context("reading password length"),
    }
    let len = u16::from_be_bytes(len_buf) as usize;
    ensure!(
        (1..=256).contains(&len),
        "invalid password length ({len})"
    );
    let mut pw = Zeroizing::new(vec![0u8; len]);
    reader
        .read_exact(&mut pw)
        .context("reading password bytes")?;
    validate_password_bytes(&pw)?;
    Ok(pw)
}

fn run_hyprctl(args: &[&str]) {
    if let Ok(mut child) = Command::new("hyprctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct HyprlandRules {
    active: bool,
}

impl HyprlandRules {
    fn install() -> Self {
        let active = env::var_os("HYPRLAND_INSTANCE_SIGNATURE")
            .is_some_and(|v| !v.is_empty());
        if active {
            run_hyprctl(&[
                "eval",
                r#"local r={name="frostlight-password",enabled=true,match={class="^frostlight-password$"},float=true,center=true}; if hl.plugin and hl.plugin.hyprbars then r["hyprbars:no_bar"]=true end; hl.window_rule(r)"#,
            ]);
        }
        Self { active }
    }
}

impl Drop for HyprlandRules {
    fn drop(&mut self) {
        if self.active {
            run_hyprctl(&[
                "eval",
                r#"hl.window_rule({name="frostlight-password",enabled=false,match={class="^frostlight-password$"}})"#,
            ]);
        }
    }
}

fn helper_path() -> PathBuf {
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("frostlight-password");
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("frostlight-password")
}

/// Prompts the user for the Mac login password via `frostlight-password` over a
/// private `UnixStream::pair()`.
pub fn prompt(user: &str, host: &str) -> Result<Zeroizing<Vec<u8>>> {
    validate_user(user)?;
    ensure!(!host.is_empty(), "empty host");

    let _rules = HyprlandRules::install();
    let (mut parent_sock, child_sock) =
        UnixStream::pair().context("creating private password socket pair")?;
    parent_sock.set_read_timeout(Some(PROMPT_TIMEOUT))?;

    let mut child = Command::new(helper_path())
        .args([user, host])
        .stdin(Stdio::from(OwnedFd::from(child_sock)))
        .stdout(Stdio::null())
        .spawn()
        .context("launching frostlight-password helper")?;

    let read_res = read_framed_password(&mut parent_sock);
    drop(parent_sock);
    let status = child
        .wait()
        .context("waiting for frostlight-password helper")?;
    let pw = read_res?;
    ensure!(status.success(), "Unlock cancelled");
    Ok(pw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn framed_password_delivery_and_validation() -> Result<()> {
        let (mut r, mut w) = UnixStream::pair()?;
        w.write_all(&6u16.to_be_bytes())?;
        w.write_all(b"Abc!12")?;
        drop(w);
        let pw = read_framed_password(&mut r)?;
        assert_eq!(&*pw, b"Abc!12");

        // Closed stream -> cancelled.
        let (mut r2, w2) = UnixStream::pair()?;
        drop(w2);
        assert!(read_framed_password(&mut r2).is_err());

        // Length 0 or > 256 rejected.
        let (mut r3, mut w3) = UnixStream::pair()?;
        w3.write_all(&0u16.to_be_bytes())?;
        drop(w3);
        assert!(read_framed_password(&mut r3).is_err());

        let (mut r4, mut w4) = UnixStream::pair()?;
        w4.write_all(&257u16.to_be_bytes())?;
        drop(w4);
        assert!(read_framed_password(&mut r4).is_err());

        // Non-ASCII rejected.
        let (mut r5, mut w5) = UnixStream::pair()?;
        w5.write_all(&3u16.to_be_bytes())?;
        w5.write_all(b"a\x00b")?;
        drop(w5);
        assert!(read_framed_password(&mut r5).is_err());
        Ok(())
    }
}
