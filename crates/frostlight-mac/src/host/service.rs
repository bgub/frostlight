// Only bounded, one-reply requests go through this process. A live stream
// owns its input state, encoder and (possibly) virtual display until EOF.
use super::{frostlightStatus, testInput, window_ids};
use crate::protocol::line;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::{CString, c_char},
    fs::{self, File, TryLockError},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const START: Duration = Duration::from_secs(8);
const MAX_REPLY: usize = 32 * 1024 * 1024;
const IDLE: u64 = 15 * 60;
const BUSY: u64 = 10;
static DEADLINE: AtomicU64 = AtomicU64::new(IDLE);

unsafe extern "C" {
    fn geteuid() -> u32;
    fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
    fn frostlightRunQueries();
    fn frostlightQuery(kind: *const c_char, wid: u32, pid: i32, out: *mut std::ffi::c_void);
}

pub(super) fn handles(args: &[String]) -> bool {
    matches!(
        args.first().map(String::as_str),
        Some("status" | "test" | "catalog" | "targets" | "preview")
    )
}

pub(super) fn private_dir(path: &Path) -> Result<()> {
    if let Err(e) = fs::DirBuilder::new().mode(0o700).create(path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == unsafe { geteuid() } && m.mode() & 0o077 == 0,
        "frostlight IPC directory is not private"
    );
    Ok(())
}

// SSH and LaunchServices don't always share TMPDIR. A new executable gets
// its own socket, even while the old host finishes an in-flight request.
fn endpoint(exe: &Path) -> Result<PathBuf> {
    let m = exe.metadata()?;
    let root = PathBuf::from(format!("/tmp/beam-{}", unsafe { geteuid() }));
    private_dir(&root)?;
    Ok(root.join(format!(
        "q1-{:x}-{:x}-{:x}-{:x}",
        m.dev(),
        m.ino(),
        m.mtime(),
        m.mtime_nsec()
    )))
}

pub(super) fn check_peer(socket: &UnixStream) -> Result<()> {
    let (mut uid, mut gid) = (0, 0);
    let rc = unsafe { getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) };
    ensure!(
        rc == 0 && uid == unsafe { geteuid() },
        "Wrong frostlight socket owner"
    );
    Ok(())
}

fn try_lock(path: &Path) -> io::Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

// Only an absent or retired host permits a launch, including after we lock.
fn try_connect(path: &Path) -> Result<Option<UnixStream>> {
    match UnixStream::connect(path) {
        Ok(socket) => {
            check_peer(&socket)?;
            Ok(Some(socket))
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

fn connect(path: &Path) -> Result<UnixStream> {
    let start = Instant::now();
    let mut launching = None;
    loop {
        if let Some(socket) = try_connect(path)? {
            return Ok(socket);
        }
        ensure!(
            start.elapsed() < START,
            "frostlight query host startup timed out"
        );
        if launching.is_none()
            && let Some(lock) = try_lock(&path.with_file_name("launch"))?
        {
            // Another bridge may have finished launching before we locked.
            if let Some(socket) = try_connect(path)? {
                return Ok(socket);
            }
            // A retiring host may have been replaced during the retry.
            ensure!(
                endpoint(&env::current_exe()?)? == path,
                "frostlight updated"
            );
            super::launch(&["--queries"])?;
            launching = Some(lock);
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn exchange(mut socket: UnixStream, request: &str) -> Result<Vec<u8>> {
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    socket.set_read_timeout(Some(Duration::from_secs(BUSY + 2)))?;
    writeln!(socket, "{request}")?;
    let mut header = [0; 4];
    socket.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header) as usize;
    ensure!(size <= MAX_REPLY, "frostlight response too large");
    let mut data = vec![0; size];
    socket.read_exact(&mut data)?;
    Ok(data)
}

pub(super) fn bridge(args: &[String]) -> Result<()> {
    ensure!(
        args.iter()
            .all(|s| !s.is_empty() && !s.contains([' ', '\n', '\r'])),
        "Invalid frostlight query"
    );
    let request = args.join(" ");
    ensure!(request.len() < 512, "frostlight query too long");
    let path = endpoint(&env::current_exe()?)?;
    let data = forward(&path, &request)?;
    io::stdout().lock().write_all(&data)?;
    Ok(())
}

fn forward(path: &Path, request: &str) -> Result<Vec<u8>> {
    let result = exchange(connect(path)?, request);
    // An idle host can retire just as a bridge connects.
    match result {
        Err(e)
            if e.downcast_ref::<io::Error>().is_some_and(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                )
            }) =>
        {
            exchange(connect(path)?, request)
        }
        other => other,
    }
}

fn frame(out: &mut impl Write, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= MAX_REPLY, "frostlight response too large");
    out.write_all(&(data.len() as u32).to_be_bytes())?;
    out.write_all(data)?;
    out.flush()?;
    Ok(())
}

pub(super) fn resident() -> Result<()> {
    let exe = env::current_exe()?;
    let path = endpoint(&exe)?;
    resident_loop(io::stdin().lock(), io::stdout().lock(), |request| {
        // Never let an old SSH bridge silently follow a bundle replacement.
        ensure!(endpoint(&exe)? == path, "frostlight updated");
        forward(&path, request)
    })
}

fn resident_loop(
    mut input: impl BufRead,
    mut out: impl Write,
    mut dispatch: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<()> {
    out.write_all(b"FROSTLIGHT-RESIDENT 1\n")?;
    out.flush()?;
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.by_ref().take(512).read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let Some(command) = line.strip_suffix(b"\n") else {
            // Never interpret the tail of a truncated request as a new command.
            return frame(&mut out, b"ERROR missing or oversized request line\n");
        };
        // Deliberately narrower than the one-shot query and local IPC protocols.
        let Ok(request @ ("ping" | "catalog" | "targets" | "status")) =
            std::str::from_utf8(command)
        else {
            frame(&mut out, b"ERROR invalid resident request\n")?;
            continue;
        };
        match dispatch(request) {
            Ok(data) => frame(&mut out, &data)?,
            Err(e) => {
                frame(&mut out, b"ERROR frostlight query host unavailable\n")?;
                return Err(e);
            }
        }
    }
}

// Called synchronously on the query worker, never from a late capture callback.
#[unsafe(no_mangle)]
unsafe extern "C" fn frostlightQueryReply(out: *mut Vec<u8>, bytes: *const u8, len: usize) {
    if len > MAX_REPLY {
        unsafe { (*out).extend_from_slice(b"ERROR frostlight response too large\n") };
    } else if len != 0 {
        unsafe { (*out).extend_from_slice(std::slice::from_raw_parts(bytes, len)) };
    }
}

fn query(request: &str) -> Result<Vec<u8>> {
    let args: Vec<_> = request.split(' ').collect();
    let (wid, pid) = match args.as_slice() {
        ["ping"] => return Ok(b"PONG\n".to_vec()),
        ["status"] => {
            let s = unsafe { frostlightStatus() };
            return Ok(
                format!("capture={} input={} AX={}\n", s & 1, s >> 1 & 1, s >> 2 & 1).into_bytes(),
            );
        }
        ["test"] => {
            ensure!(unsafe { testInput() }, "Input test failed");
            return Ok(b"Command+C event OK\n".to_vec());
        }
        ["targets" | "catalog"] => (0, 0),
        ["preview", id, pid] => window_ids(id, pid)?,
        _ => bail!("Invalid frostlight query"),
    };
    let kind = CString::new(args[0])?;
    let mut reply = Vec::new();
    unsafe {
        frostlightQuery(
            kind.as_ptr(),
            wid,
            pid,
            std::ptr::from_mut(&mut reply).cast(),
        )
    };
    Ok(reply)
}

// Setup can ask an existing query host to retire without starting a new one.
// No streaming process listens here.
pub(super) fn retire() -> Result<()> {
    let mut socket = UnixStream::connect(endpoint(&env::current_exe()?)?)?;
    check_peer(&socket)?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    socket.write_all(b"retire\n")?;
    Ok(())
}

fn serve(mut socket: UnixStream) -> Result<bool> {
    check_peer(&socket)?;
    socket.set_read_timeout(Some(Duration::from_secs(1)))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut request = String::new();
    line(&mut BufReader::new(&socket), &mut request)?;
    if request == "retire" {
        return Ok(true);
    }
    let data = query(&request).unwrap_or_else(|e| format!("ERROR {e}\n").into_bytes());
    frame(&mut socket, &data)?;
    Ok(false)
}

fn shutdown(path: &Path) -> ! {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path.with_extension("owner"));
    process::exit(0);
}

pub(super) fn run() -> Result<()> {
    let exe = env::current_exe()?;
    let path = endpoint(&exe)?;
    let Some(_owner) = try_lock(&path.with_extension("owner"))? else {
        return Ok(());
    };
    if let Ok(m) = path.symlink_metadata() {
        ensure!(
            m.file_type().is_socket(),
            "Unexpected file at frostlight socket path"
        );
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path).context("Binding frostlight query socket")?;
    let start = Instant::now();
    // One request at a time keeps preview/cache ownership simple. The OS
    // queues concurrent connects. Never let a stalled framework strand the host.
    let cleanup = path.clone();
    thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(socket) = socket else { break };
            DEADLINE.store(start.elapsed().as_secs() + BUSY, Ordering::Release);
            if let Ok(true) = serve(socket) {
                shutdown(&cleanup);
            }
            DEADLINE.store(start.elapsed().as_secs() + IDLE, Ordering::Release);
        }
        process::exit(1);
    });
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(1));
            let remaining = DEADLINE
                .load(Ordering::Acquire)
                .saturating_sub(start.elapsed().as_secs());
            if remaining == 0 || (remaining > BUSY && endpoint(&exe).ok().as_ref() != Some(&path)) {
                shutdown(&path);
            }
        }
    });
    unsafe { frostlightRunQueries() };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn replies(out: &[u8]) -> Vec<&[u8]> {
        let mut bytes = out.strip_prefix(b"FROSTLIGHT-RESIDENT 1\n").unwrap();
        let mut result = Vec::new();
        while !bytes.is_empty() {
            let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
            assert!(size <= MAX_REPLY);
            result.push(&bytes[4..4 + size]);
            bytes = &bytes[4 + size..];
        }
        result
    }

    #[test]
    fn resident_replies_stay_framed_across_empty_results_and_query_errors() -> Result<()> {
        let mut out = Vec::new();
        let input = BufReader::with_capacity(1, &b"ping\ncatalog\ntargets\nstatus\nping\n"[..]);
        resident_loop(input, &mut out, |request| match request {
            "ping" => query(request),
            "catalog" => Ok(b"ERROR permission denied\n".to_vec()),
            "targets" => Ok(Vec::new()),
            "status" => Ok(b"capture=0 input=0 AX=0\n".to_vec()),
            _ => unreachable!(),
        })?;
        assert_eq!(
            replies(&out),
            [
                &b"PONG\n"[..],
                b"ERROR permission denied\n",
                b"",
                b"capture=0 input=0 AX=0\n",
                b"PONG\n",
            ]
        );
        Ok(())
    }

    #[test]
    fn resident_rejects_everything_outside_its_allowlist() -> Result<()> {
        let mut out = Vec::new();
        let input = b"\npreview 1 1\ntest\nretire\nopen-app id\nwire2 control main\nping\r\nping\0\n\xff\nstatus extra\nping\n";
        resident_loop(&input[..], &mut out, |request| {
            assert_eq!(request, "ping");
            query(request)
        })?;
        let frames = replies(&out);
        assert_eq!(frames.len(), 11);
        assert!(frames[..10].iter().all(|data| data.starts_with(b"ERROR ")));
        assert_eq!(frames[10], b"PONG\n");
        Ok(())
    }

    #[test]
    fn resident_stops_on_eof_truncation_or_overflow() -> Result<()> {
        for input in [
            vec![],
            b"ping".to_vec(),
            [vec![b'x'; 512], b"ping\n".to_vec()].concat(),
        ] {
            let mut out = Vec::new();
            resident_loop(input.as_slice(), &mut out, |_| unreachable!())?;
            let frames = replies(&out);
            assert_eq!(frames.len(), usize::from(!input.is_empty()));
            assert!(frames.iter().all(|data| data.starts_with(b"ERROR ")));
        }
        Ok(())
    }

    #[test]
    fn resident_closes_on_transport_failure() {
        let mut out = Vec::new();
        let result = resident_loop(&b"ping\ncatalog\n"[..], &mut out, |request| {
            assert_eq!(request, "ping");
            bail!("host replaced")
        });
        assert!(result.is_err());
        assert_eq!(
            replies(&out),
            [&b"ERROR frostlight query host unavailable\n"[..]]
        );
    }

    #[test]
    fn query_lock_and_socket_distinguish_contention_from_errors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("socket");
        assert!(try_connect(&path)?.is_none());
        let listener = UnixListener::bind(&path)?;
        assert!(try_connect(&path)?.is_some());
        drop(listener);
        assert!(try_connect(&path)?.is_none());

        let lock = dir.path().join("launch");
        let owner = try_lock(&lock)?.unwrap();
        assert!(try_lock(&lock)?.is_none());
        drop(owner);
        assert!(try_lock(&lock)?.is_some());
        assert!(try_lock(dir.path()).is_err());
        assert!(try_connect(&lock.join("child")).is_err());
        Ok(())
    }

    #[test]
    fn ping_reconnects_when_the_query_host_retires() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("socket");
        let server = UnixListener::bind(&path)?;
        thread::scope(|scope| -> Result<()> {
            let client = scope.spawn(|| forward(&path, "ping"));
            // Consume the first request but retire before sending a reply.
            let mut first = server.accept()?.0;
            let mut request = [0; 5];
            first.read_exact(&mut request)?;
            assert_eq!(&request, b"ping\n");
            drop(first);
            assert!(!serve(server.accept()?.0)?);
            assert_eq!(client.join().unwrap()?, b"PONG\n");
            Ok(())
        })
    }

    #[test]
    fn private_directory_rejects_links_and_shared_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("user");
        private_dir(&path)?;
        private_dir(&path)?;
        assert_eq!(path.metadata()?.mode() & 0o777, 0o700);
        let link = dir.path().join("link");
        symlink(&path, &link)?;
        assert!(private_dir(&link).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        assert!(private_dir(&path).is_err());
        Ok(())
    }

    #[test]
    fn streams_and_input_never_enter_query_host() {
        for name in [
            "main",
            "virtual",
            "window",
            "mirror",
            "pattern",
            "bench",
            "K",
            "--queries",
        ] {
            assert!(!handles(&[name.to_owned()]));
            assert!(query(name).is_err());
        }
        for invalid in [
            "preview 0 2",
            "preview 5 -1",
            "preview 2 3 more",
            "open-app ../bad",
            "open-app -a",
            "catalog more",
            "status\0",
            "test bad",
        ] {
            assert!(query(invalid).is_err());
        }
    }

    #[test]
    fn concurrent_clients_get_their_own_framed_replies() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("socket");
        let server = UnixListener::bind(&path)?;
        let requests = ["preview 0 1", "catalog extra", "preview 1 0", "main"];
        thread::scope(|scope| -> Result<()> {
            for request in requests {
                let path = &path;
                scope.spawn(move || {
                    let socket = UnixStream::connect(path).unwrap();
                    check_peer(&socket).unwrap();
                    let reply = exchange(socket, request).unwrap();
                    let expected = if request.starts_with("preview") {
                        "ERROR Invalid window target\n"
                    } else {
                        "ERROR Invalid frostlight query\n"
                    };
                    assert_eq!(reply, expected.as_bytes());
                });
            }
            for _ in requests {
                serve(server.accept()?.0)?;
            }
            Ok(())
        })
    }

    #[test]
    fn bounded_binary_replies() -> Result<()> {
        for (size, bytes, ok) in [
            (0, &b""[..], true),
            (3, b"\0\n\xff", true),
            (4, b"abc", false),
            (MAX_REPLY + 1, b"", false),
        ] {
            let (client, mut server) = UnixStream::pair()?;
            server.write_all(&(size as u32).to_be_bytes())?;
            server.write_all(bytes)?;
            server.shutdown(std::net::Shutdown::Write)?;
            let result = exchange(client, "targets");
            assert_eq!(result.is_ok(), ok);
            if ok {
                assert_eq!(result?, bytes);
            }
        }
        Ok(())
    }
}
