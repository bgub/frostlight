use super::*;
use crate::protocol::line;
use std::io::{BufReader, Read};

#[test]
fn pacing_tracks_excess_latency_and_recovers() {
    let ms = Duration::from_millis;
    let mut pace = Pace::default();
    pace.observe(ms(90), false);
    pace.observe(ms(100), true);
    assert_eq!(pace.gap, ms(4));
    pace.observe(ms(120), true);
    assert_eq!(pace.gap, ms(8));
    pace.observe(ms(108), true);
    assert_eq!(pace.gap, ms(8));
    for _ in 0..10 {
        pace.observe(ms(150), true);
    }
    assert_eq!(pace.gap, ms(64));
    pace.observe(ms(92), true);
    assert_eq!(pace.gap, ms(48));
    for _ in 0..12 {
        pace.observe(ms(90), true);
    }
    assert_eq!(pace.gap, ms(4));
}

#[test]
fn refocus_releases_controls_mid_drop_without_restarting_upload() -> Result<()> {
    let (socket, peer) = UnixStream::pair()?;
    peer.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut reader = BufReader::new(peer);
    let tx = Sender::with_prepare(&socket, true, |_| Ok(vec![7; CHUNK + 1]))?;
    let mut text = String::new();
    for expected in ["PING 1", "I 0 C"] {
        line(&mut reader, &mut text)?;
        assert_eq!(text, expected);
    }
    tx.state.queue.lock().unwrap().pace.gap = Duration::from_secs(10);
    tx.paste(Some(vec!["image.png".into()]))?;
    line(&mut reader, &mut text)?;
    assert_eq!(text, format!("X 1 {} 0 {CHUNK}", CHUNK + 1));
    reader.read_exact(&mut [0; CHUNK])?;
    tx.send(Command::Key(2, true, false, 0))?;
    tx.focus_lost(true)?;
    line(&mut reader, &mut text)?;
    assert_eq!(text, "I 0 R 0 0 0 0");
    tx.state.queue.lock().unwrap().pace.gap = Duration::ZERO;
    tx.send(Command::Focus)?;
    line(&mut reader, &mut text)?;
    assert_eq!(text, format!("X 1 {} {CHUNK} 1", CHUNK + 1));
    reader.read_exact(&mut [0])?;
    for expected in ["COMMIT 1 0", "I 0 F"] {
        line(&mut reader, &mut text)?;
        assert_eq!(text, expected);
    }
    Ok(())
}

#[test]
fn wake_during_pacing_and_cancel_before_typing() -> Result<()> {
    let (socket, peer) = UnixStream::pair()?;
    peer.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut reader = BufReader::new(peer);
    let tx = Sender::with_prepare(&socket, true, |_| Ok(vec![7; 2 * CHUNK]))?;
    let mut text = String::new();
    line(&mut reader, &mut text)?;
    assert_eq!(text, "PING 1");
    tx.pong(1);
    line(&mut reader, &mut text)?;
    assert_eq!(text, "I 0 C");
    // Force a long wait to prove notifications and heartbeat deadlines preempt it.
    tx.state.queue.lock().unwrap().pace.gap = Duration::from_secs(10);
    tx.paste(None)?;
    line(&mut reader, &mut text)?;
    assert_eq!(text, format!("X 1 {} 0 {CHUNK}", 2 * CHUNK));
    reader.read_exact(&mut [0; CHUNK])?;
    tx.send(Command::Key(2, true, false, 0))?;
    tx.send(Command::Key(2, false, false, 0))?;
    tx.send(Command::Key(55, false, false, 0))?;
    tx.send(Command::Mute(true))?;
    tx.send(Command::Mute(false))?;
    tx.ack(3, 4)?;
    let mut controls = vec![];
    let mut ack = false;
    loop {
        line(&mut reader, &mut text)?;
        match text.as_str() {
            "PING 2" => break,
            "A 3 4" => ack = true,
            _ => controls.push(text.clone()),
        }
    }
    assert!(ack);
    assert_eq!(controls, ["I 0 K 55 0 0 0", "I 0 U 1", "I 0 U 0"]);
    tx.send(Command::Reset)?;
    for expected in ["CANCEL 1", "I 0 R 0 0 0 0"] {
        line(&mut reader, &mut text)?;
        assert_eq!(text, expected);
    }
    Ok(())
}

// Real Sender and kernel socket buffers, synthetic 16 KiB / 2 ms receiver.
// Timestamp the ACK at enqueue and measure it at the peer, including queued bytes.
fn upload(paced: bool) -> Result<u128> {
    const SIZE: usize = 8 * 1024 * 1024;
    let (socket, peer) = UnixStream::pair()?;
    peer.set_read_timeout(Some(Duration::from_secs(4)))?;
    let mut reader = BufReader::new(peer);
    let tx = Sender::with_prepare(&socket, true, |_| Ok(vec![42; SIZE]))?;
    let mut text = String::new();
    if !paced {
        tx.state.queue.lock().unwrap().pace.gap = Duration::ZERO;
    }
    let mut offset = 0;
    let mut delays = Vec::new();
    let mut committed = false;
    let start = Instant::now();
    loop {
        line(&mut reader, &mut text)?;
        let fields: Vec<_> = text.split_ascii_whitespace().collect();
        match fields.as_slice() {
            ["PING", id] => tx.pong(id.parse()?),
            ["I", "0", "C"] => {
                tx.paste(Some(vec![]))?;
                tx.send(Command::Key(2, true, false, 0))?;
                tx.send(Command::Key(2, false, false, 0))?;
            }
            ["X", ..] => {
                assert_eq!(text, format!("X 1 {SIZE} {offset} {CHUNK}"));
                let mut bytes = [0; CHUNK];
                reader.read_exact(&mut bytes)?;
                assert_eq!(bytes, [42; CHUNK]);
                offset += CHUNK;
                thread::sleep(Duration::from_millis(2));
                let chunk = offset / CHUNK;
                if chunk.is_multiple_of(4) && chunk <= 448 {
                    tx.ack(chunk as u64, start.elapsed().as_micros() as u64)?;
                }
            }
            ["A", id, sent] => {
                assert_eq!(id.parse::<usize>()?, (delays.len() + 1) * 4);
                delays.push(start.elapsed().as_micros() - sent.parse::<u128>()?);
            }
            ["COMMIT", "1", "0"] => {
                assert_eq!(offset, SIZE);
                assert_eq!(delays.len(), 112);
                committed = true;
            }
            ["I", "0", "K", "2", "1", "0", "0"] if committed => {
                line(&mut reader, &mut text)?;
                assert_eq!(text, "I 0 K 2 0 0 0");
                break;
            }
            _ => panic!("unexpected record {text}"),
        }
    }
    delays.sort_unstable();
    let p95 = delays[(delays.len() * 95).div_ceil(100) - 1];
    eprintln!(
        "paced={paced} transfer_ms={} ack_n={} peer_p95_us={p95} peer_max_us={}",
        start.elapsed().as_millis(),
        delays.len(),
        delays.last().unwrap()
    );
    Ok(p95)
}

#[test]
#[ignore = "timing comparison on a quiet Linux host"]
fn compare_upload_pacing() -> Result<()> {
    let unpaced = upload(false)?;
    let paced = upload(true)?;
    assert!(paced < unpaced, "peer ACK p95 did not improve");
    Ok(())
}

mod ssh;
