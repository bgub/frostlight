// Wayland owns clipboard negotiation on Linux; macOS uses NSPasteboard.
// Never inspect the local clipboard until an explicit paste gesture.
use crate::protocol::MAX_TRANSFER;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use url::Url;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn frostlight_mac_clipboard_read(out_data: *mut *mut u8, out_len: *mut usize) -> bool;
    fn frostlight_mac_clipboard_write_text(utf8: *const u8, len: usize) -> bool;
    fn frostlight_mac_clipboard_write_png(png: *const u8, len: usize) -> bool;
    fn frostlight_mac_clipboard_write_files(
        paths: *const *const std::ffi::c_char,
        count: usize,
    ) -> bool;
    fn frostlight_mac_free(ptr: *mut std::ffi::c_void);
    #[cfg(test)]
    fn frostlight_mac_clipboard_selftest(file_path: *const std::ffi::c_char) -> bool;
}

#[cfg(target_os = "linux")]
fn paste(args: &[&str]) -> Result<Vec<u8>> {
    let mut child = Command::new("timeout")
        .args(["-k", "1", "4", "wl-paste"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .unwrap()
        .take(MAX_TRANSFER as u64 + 1)
        .read_to_end(&mut bytes);
    let status = child.wait()?;
    result?;
    ensure!(
        status.success() && bytes.len() < MAX_TRANSFER,
        "Clipboard unavailable or larger than 64 MiB"
    );
    Ok(bytes)
}
#[cfg(target_os = "linux")]
pub fn local() -> Result<Vec<u8>> {
    let formats = String::from_utf8(paste(&["--list-types"])?)?;
    for (mime, kind) in [
        ("text/uri-list", b'F'),
        ("image/png", b'I'),
        ("text/plain;charset=utf-8", b'T'),
        ("text/plain", b'T'),
        ("UTF8_STRING", b'T'),
    ] {
        if !formats.lines().any(|m| m == mime) {
            continue;
        }
        let data = paste(&["-n", "-t", mime])?;
        if kind == b'F' {
            let paths = std::str::from_utf8(&data)?
                .lines()
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                .map(|s| {
                    Url::parse(s)?
                        .to_file_path()
                        .map_err(|_| anyhow::anyhow!("Only local files are supported"))
                })
                .collect::<Result<Vec<_>>>()?;
            return files(&paths);
        }
        let mut packet = vec![kind];
        packet.extend(data);
        return Ok(packet);
    }
    bail!("Copy text, a PNG image or regular files first")
}
#[cfg(target_os = "macos")]
pub fn local() -> Result<Vec<u8>> {
    let mut ptr = std::ptr::null_mut();
    let mut len = 0usize;
    let ok = unsafe { frostlight_mac_clipboard_read(&mut ptr, &mut len) };
    ensure!(
        ok && !ptr.is_null() && (1..=MAX_TRANSFER).contains(&len),
        "Copy text, a PNG image or regular files first"
    );
    let packet = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
    unsafe { frostlight_mac_free(ptr.cast()) };
    if packet[0] == b'P' {
        use std::os::unix::ffi::OsStrExt;
        let paths: Vec<PathBuf> = packet[1..]
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| PathBuf::from(std::ffi::OsStr::from_bytes(s)))
            .collect();
        return files(&paths);
    }
    Ok(packet)
}
pub fn files(paths: &[PathBuf]) -> Result<Vec<u8>> {
    ensure!((1..=64).contains(&paths.len()), "Select 1–64 files");
    let mut bytes = vec![b'F'];
    for path in paths {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid filename")?;
        ensure!(
            name.len() <= 255 && !name.contains(':'),
            "Unsupported filename"
        );
        // Inspect the descriptor we will actually read. Refuse final
        // symlinks, and never block opening a FIFO dropped into the window.
        let file = fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)?;
        let info = file.metadata()?;
        ensure!(info.is_file(), "Only regular files can be transferred");
        ensure!(
            info.len() <= MAX_TRANSFER as u64
                && bytes.len() + 6 + name.len() + info.len() as usize <= MAX_TRANSFER,
            "Transfer exceeds 64 MiB"
        );
        bytes.extend((name.len() as u16).to_be_bytes());
        bytes.extend((info.len() as u32).to_be_bytes());
        bytes.extend(name.as_bytes());
        ensure!(
            file.take(info.len() + 1).read_to_end(&mut bytes)? as u64 == info.len(),
            "File changed during transfer"
        );
    }
    Ok(bytes)
}
// Clipboard managers may keep URIs after the viewer exits. Give delayed
// readers an hour, sweep on the next file transfer and cap the entire spool.
const RETENTION: std::time::Duration = std::time::Duration::from_secs(3600);
const SPOOL_LIMIT: u64 = 4 * MAX_TRANSFER as u64;

struct Staged {
    dir: tempfile::TempDir,
    #[cfg(any(target_os = "linux", test))]
    uris: Vec<u8>,
    #[cfg(target_os = "macos")]
    paths: Vec<PathBuf>,
}

fn prune(root: &Path, now: std::time::SystemTime) -> Result<u64> {
    let mut used = 0u64;
    for item in fs::read_dir(root)? {
        let item = item?;
        if !item.file_type()?.is_dir()
            || !item.file_name().as_encoded_bytes().starts_with(b"batch-")
        {
            continue;
        }
        let path = item.path();
        let files = path.join("files");
        if !path
            .join(".frostlight-v1")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
            || !files.symlink_metadata().is_ok_and(|m| m.is_dir())
        {
            continue;
        }
        if now
            .duration_since(item.metadata()?.modified()?)
            .unwrap_or_default()
            >= RETENTION
        {
            fs::remove_dir_all(path)?;
            continue;
        }
        for f in fs::read_dir(files)? {
            match f.and_then(|entry| entry.metadata()) {
                Ok(meta) => used = used.saturating_add(meta.len().max(4096)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(used)
}

fn extract(mut data: &[u8], runtime: &Path) -> Result<Staged> {
    use std::os::unix::fs::DirBuilderExt;
    ensure!(runtime.is_absolute(), "Invalid runtime directory");
    let root = runtime.join("frostlight-transfers");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "Invalid transfer directory"
    );
    let lock = fs::File::open(&root)?;
    lock.lock()?;
    let mut used = prune(&root, std::time::SystemTime::now())?;
    let dir = tempfile::Builder::new()
        .prefix("batch-")
        .tempdir_in(&root)?;
    let files = dir.path().join("files");
    fs::create_dir(&files)?;
    fs::File::create_new(dir.path().join(".frostlight-v1"))?;
    let mut uris = String::new();
    #[cfg(target_os = "macos")]
    let mut paths = Vec::new();
    let mut count = 0;
    while !data.is_empty() {
        count += 1;
        ensure!(count <= 64 && data.len() >= 6, "Invalid file header");
        let n = u16::from_be_bytes(data[0..2].try_into()?) as usize;
        let len = u32::from_be_bytes(data[2..6].try_into()?) as usize;
        data = &data[6..];
        ensure!(
            (1..=255).contains(&n) && n + len <= data.len(),
            "Invalid file size"
        );
        let name = std::str::from_utf8(&data[..n])?;
        ensure!(
            !name.contains(['/', '\\', '\0']) && !matches!(name, "." | ".."),
            "Invalid filename"
        );
        used = used.saturating_add((len as u64).max(4096));
        ensure!(
            used <= SPOOL_LIMIT,
            "Temporary file transfer storage full. Try again later."
        );
        let path = files.join(name);
        fs::File::create_new(&path)?.write_all(&data[n..n + len])?;
        uris.push_str(
            Url::from_file_path(&path)
                .map_err(|_| anyhow::anyhow!("Invalid file path"))?
                .as_str(),
        );
        uris.push_str("\r\n");
        #[cfg(target_os = "macos")]
        paths.push(path);
        data = &data[n + len..];
    }
    ensure!(count > 0, "Empty file list");
    Ok(Staged {
        dir,
        #[cfg(any(target_os = "linux", test))]
        uris: uris.into_bytes(),
        #[cfg(target_os = "macos")]
        paths,
    })
}
#[cfg(target_os = "linux")]
pub fn publish(packet: Vec<u8>, drag: bool) -> Result<()> {
    let (&kind, data) = packet.split_first().context("Missing clipboard type")?;
    let mut staged = None;
    let uris;
    let (mime, data) = match kind {
        b'T' if !drag => {
            std::str::from_utf8(data)?;
            ("text/plain;charset=utf-8", data)
        }
        b'I' if !drag && data.starts_with(b"\x89PNG\r\n\x1a\n") => ("image/png", data),
        b'F' => {
            let root = crate::settings::runtime_dir()?;
            let batch = extract(data, &root)?;
            staged = Some(batch.dir);
            uris = batch.uris;
            ("text/uri-list", uris.as_slice())
        }
        _ => bail!("Invalid clipboard data"),
    };
    let mut copy = Command::new("timeout")
        .args(["-k", "1", "5", "wl-copy"])
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .spawn()?;
    let written = copy.stdin.take().unwrap().write_all(data);
    let status = copy.wait()?;
    written?;
    ensure!(status.success(), "Wayland refused clipboard data");
    if let Some(dir) = staged {
        let _ = dir.keep();
    }
    if drag {
        let tray = std::env::current_exe()?.with_file_name("frostlight-drop");
        let mut child = Command::new(tray).stdin(Stdio::piped()).spawn()?;
        child.stdin.take().unwrap().write_all(data)?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}
#[cfg(target_os = "macos")]
pub fn publish(packet: Vec<u8>, drag: bool) -> Result<()> {
    let (&kind, data) = packet.split_first().context("Missing clipboard type")?;
    match kind {
        b'T' if !drag => {
            std::str::from_utf8(data)?;
            ensure!(
                unsafe { frostlight_mac_clipboard_write_text(data.as_ptr(), data.len()) },
                "macOS refused clipboard text"
            );
        }
        b'I' if !drag && data.starts_with(b"\x89PNG\r\n\x1a\n") => {
            ensure!(
                unsafe { frostlight_mac_clipboard_write_png(data.as_ptr(), data.len()) },
                "macOS refused clipboard image"
            );
        }
        b'F' => {
            let root = crate::settings::runtime_dir()?;
            let batch = extract(data, &root)?;
            let cpaths: Vec<std::ffi::CString> = batch
                .paths
                .iter()
                .map(|p| {
                    std::ffi::CString::new(p.as_os_str().as_encoded_bytes())
                        .context("Invalid staged path")
                })
                .collect::<Result<_>>()?;
            let ptrs: Vec<*const std::ffi::c_char> = cpaths.iter().map(|s| s.as_ptr()).collect();
            ensure!(
                unsafe { frostlight_mac_clipboard_write_files(ptrs.as_ptr(), ptrs.len()) },
                "macOS refused clipboard files"
            );
            let _ = batch.dir.keep();
        }
        _ => bail!("Invalid clipboard data"),
    }
    Ok(())
}
#[cfg(target_os = "linux")]
pub fn notify(error: &str) {
    if !Command::new("timeout")
        .args([
            "-k",
            "1",
            "2",
            "notify-send",
            "--",
            "frostlight transfer",
            error,
        ])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("Frostlight transfer failed: {error}");
    }
}
#[cfg(target_os = "macos")]
pub fn notify(error: &str) {
    eprintln!("Frostlight transfer failed: {error}");
    let _ = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            "--",
            "frostlight transfer",
            error,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|mut child| {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        });
}
#[test]
fn file_round_trip() -> Result<()> {
    let root = tempfile::tempdir()?;
    let a = root.path().join("a b#界");
    let b = root.path().join("empty");
    fs::write(&a, [0, 255, 2])?;
    fs::write(&b, [])?;
    let link = root.path().join("symlink");
    std::os::unix::fs::symlink(&a, &link)?;
    assert!(files(&[link]).is_err());
    let packet = files(&[a, b])?;
    let staged = extract(&packet[1..], root.path())?;
    let uris = String::from_utf8(staged.uris)?;
    assert_eq!(uris.lines().count(), 2);
    assert_eq!(
        fs::read(
            Url::parse(uris.lines().next().unwrap())?
                .to_file_path()
                .unwrap()
        )?,
        [0, 255, 2]
    );
    for bytes in [
        &packet[1..packet.len() - 1],
        b"\0\x03\0\0\0\0../",
        b"\0\x02\0\0\0\0..",
        b"",
    ] {
        assert!(extract(bytes, root.path()).is_err());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn clipboard_formats() -> Result<()> {
    // Run with isolated stand-ins for wl-clipboard. Never talk to the user's
    // compositor or mutate the environment of another test thread.
    let Some(fixture) = std::env::var_os("FROSTLIGHT_TEST_CLIPBOARD") else {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        for (name, script) in [
            ("wl-copy", r#"printf '%s' "$2" > mime; cat > data"#),
            (
                "wl-paste",
                r#"if [ "$1" = --list-types ]; then cat mime; else test "$3" = "$(cat mime)" && cat data; fi"#,
            ),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{script}\n"))?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        for tool in ["timeout", "cat"] {
            std::os::unix::fs::symlink(format!("/usr/bin/{tool}"), dir.path().join(tool))?;
        }
        let status = Command::new(std::env::current_exe()?)
            .args(["--exact", "viewer::clipboard::clipboard_formats"])
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("FROSTLIGHT_TEST_CLIPBOARD", dir.path())
            .status()?;
        ensure!(status.success(), "Clipboard format test failed");
        return Ok(());
    };
    assert_eq!(
        std::env::current_dir()?,
        Path::new(&fixture).canonicalize()?
    );
    assert_eq!(std::env::var_os("PATH"), Some(fixture));
    let path = std::env::current_dir()?.join("frostlight file #1");
    fs::write(&path, [255, 0, 3])?;
    for packet in [
        "TEmoji 👋\n".as_bytes().to_vec(),
        b"I\x89PNG\r\n\x1a\n".to_vec(),
        files(&[path])?,
    ] {
        publish(packet.clone(), false)?;
        assert_eq!(local()?, packet);
    }
    fs::remove_file("wl-paste")?;
    fs::remove_file("wl-copy")?;
    assert!(local().is_err());
    assert!(publish(b"Ttest".to_vec(), false).is_err());
    notify("Synthetic failure");
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn clipboard_formats_macos() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("frostlight file #1");
    fs::write(&path, [255, 0, 3])?;
    let cpath = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    assert!(unsafe { frostlight_mac_clipboard_selftest(cpath.as_ptr()) });
    Ok(())
}

#[test]
fn staged_files_expire_without_following_links() -> Result<()> {
    let root = tempfile::tempdir()?;
    let batch = extract(b"\x00\x01\x00\x00\x00\x01xy", root.path())?;
    let path = batch.dir.keep();
    let spool = path.parent().unwrap();
    let outside = root.path().join("unrelated");
    fs::create_dir(&outside)?;
    std::os::unix::fs::symlink(&outside, spool.join("batch-link"))?;
    let now = std::time::SystemTime::now();
    let sparse = path.join("files/sparse-fixture");
    fs::create_dir(spool.join("batch-unrelated"))?;
    fs::File::create_new(&sparse)?.set_len(SPOOL_LIMIT)?;
    assert!(extract(b"\x00\x01\x00\x00\x00\x01xy", root.path()).is_err());
    fs::remove_file(sparse)?;
    assert_eq!(prune(spool, now)?, 4096);
    assert_eq!(fs::read(path.join("files/x"))?, b"y");
    assert_eq!(
        prune(spool, now + RETENTION + std::time::Duration::from_secs(10))?,
        0
    );
    assert!(spool.join("batch-unrelated").exists());
    assert!(!path.exists() && outside.exists() && spool.join("batch-link").is_symlink());
    Ok(())
}
