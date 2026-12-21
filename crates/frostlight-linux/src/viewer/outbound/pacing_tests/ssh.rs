// Opt-in transport test. Neither endpoint starts the app or touches a clipboard.
use super::*;
use std::{
    io::BufRead,
    os::fd::OwnedFd,
    process::{Command as Process, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
};

const SIZE: usize = 8 * 1024 * 1024;
const SINK: &str = r#"
import sys
r = sys.stdin.buffer
offset = 0
print("ready", flush=True)
for line in r:
    if line.startswith(b"X "):
        if line != f"X 1 8388608 {offset} 16384\n".encode() or offset >= 8388608:
            raise ValueError("chunk order")
        if r.read(16384) != b"*" * 16384:
            raise ValueError("payload")
        offset += 16384
        continue
    if line.startswith(b"COMMIT ") and offset != 8388608:
        raise ValueError("short upload")
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()
    if line == b"I 0 F\n":
        break
"#;

fn p95(mut samples: Vec<Duration>) -> u128 {
    samples.sort_unstable();
    samples[(samples.len() * 95).div_ceil(100) - 1].as_micros()
}

fn measure(socket: &UnixStream, paced: bool) -> Result<()> {
    let mut reader = BufReader::new(socket.try_clone()?);
    let mut text = String::new();
    line(&mut reader, &mut text)?;
    ensure!(text == "ready");
    let tx = Sender::with_prepare(socket, true, |_| Ok(vec![42; SIZE]))?;
    if !paced {
        tx.state.queue.lock().unwrap().pace.gap = Duration::ZERO;
    }
    line(&mut reader, &mut text)?;
    ensure!(text == "PING 1");
    tx.pong(1);
    line(&mut reader, &mut text)?;
    ensure!(text == "I 0 C");

    let (echo, replies) = mpsc::channel();
    let receiver = thread::spawn(move || -> io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            let done = line == "I 0 F";
            if echo.send((line, Instant::now())).is_err() || done {
                break;
            }
        }
        Ok(())
    });

    let start = Instant::now();
    tx.paste(Some(vec![]))?;
    tx.send(Command::Key(2, true, false, 0))?;
    tx.send(Command::Key(2, false, false, 0))?;
    let mut due = start;
    let mut sent = Vec::new();
    let mut acks = Vec::new();
    let mut controls = Vec::new();
    let mut ping = 1;
    let mut receipt = None;
    let mut keys = 0;
    let mut skipped = 0;
    loop {
        let now = Instant::now();
        ensure!(
            now.duration_since(start) < Duration::from_secs(45),
            "trial timeout"
        );
        if receipt.is_none() && now >= due {
            due = now + Duration::from_millis(16);
            // Stay below the production queue limit even if the SSH writer stalls.
            if sent.len() - acks.len().min(controls.len()) < 12 {
                let id = sent.len() + 1;
                let ack = Instant::now();
                tx.ack(id as u64, 0)?;
                let control = Instant::now();
                tx.send(Command::Mute(id % 2 == 1))?;
                sent.push((ack, control));
            } else {
                skipped += 1;
            }
        }
        let timeout = if receipt.is_some() {
            Duration::from_secs(5)
        } else {
            due.saturating_duration_since(Instant::now())
        };
        let (reply, at) = match replies.recv_timeout(timeout) {
            Err(RecvTimeoutError::Timeout) if receipt.is_none() => continue,
            other => other?,
        };
        match reply.as_str() {
            "COMMIT 1 0" if receipt.is_none() => {
                receipt = Some(at.duration_since(start));
                // A terminal marker follows all queued probes and both keys.
                tx.send(Command::Focus)?;
            }
            "I 0 K 2 1 0 0" if receipt.is_some() && keys == 0 => keys = 1,
            "I 0 K 2 0 0 0" if keys == 1 => keys = 2,
            "I 0 F" if keys == 2 => break,
            _ if reply == format!("PING {}", ping + 1) => {
                ping += 1;
                tx.pong(ping);
            }
            _ if reply == format!("A {} 0", acks.len() + 1) => {
                acks.push(at.duration_since(sent[acks.len()].0));
            }
            _ if reply == format!("I 0 U {}", (controls.len() + 1) % 2) => {
                controls.push(at.duration_since(sent[controls.len()].1));
            }
            _ => anyhow::bail!("out-of-order echo {reply}"),
        }
    }
    receiver.join().unwrap()?;
    ensure!(!sent.is_empty() && acks.len() == sent.len() && controls.len() == sent.len());
    eprintln!(
        "paced={paced} receipt_ms={} pairs={} skipped={skipped} ack_p95_us={} control_p95_us={}",
        receipt.unwrap().as_millis(),
        sent.len(),
        p95(acks),
        p95(controls)
    );
    Ok(())
}

fn trial(host: Option<&str>, paced: bool) -> Result<()> {
    let (socket, peer) = UnixStream::pair()?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut cmd = if let Some(host) = host {
        ensure!(
            !host.is_empty()
                && !host.starts_with('-')
                && host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        );
        let mut ssh = Process::new("ssh");
        ssh.args([
            "-T",
            "-S",
            "none",
            "-oControlMaster=no",
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oUpdateHostKeys=no",
            "-oCompression=no",
            "-oClearAllForwardings=yes",
            "-a",
            "-x",
            host,
        ])
        .arg(format!("python3 -B -c '{}'", SINK.replace('\'', "'\\''")));
        ssh
    } else {
        let mut local = Process::new("python3");
        local.args(["-B", "-c", SINK]);
        local
    };
    let mut child = cmd
        .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(peer)))
        .spawn()?;
    drop(cmd);
    let result = measure(&socket, paced);
    let _ = socket.shutdown(Shutdown::Both);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    ensure!(status.success(), "sink failed: {status}");
    Ok(())
}

#[test]
#[ignore = "8 MiB per trial, SSH only with FROSTLIGHT_PACING_HOST set"]
fn compare_ssh_pacing() -> Result<()> {
    let host = std::env::var("FROSTLIGHT_PACING_HOST").ok();
    for round in 0..if host.is_some() { 4 } else { 1 } {
        trial(host.as_deref(), round % 2 == 1)?;
        trial(host.as_deref(), round % 2 == 0)?;
    }
    Ok(())
}
