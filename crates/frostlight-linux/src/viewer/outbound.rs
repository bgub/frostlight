use super::clipboard;
use crate::protocol::{Command, MAX_TRANSFER, wire::CHUNK};
use anyhow::{Result, ensure};
use std::{
    collections::VecDeque,
    io::{self, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

type Paths = Option<Vec<PathBuf>>;
enum Job {
    Input(Command, u64),
    Barrier(u64, u64),
}
fn urgent(cmd: Command) -> bool {
    matches!(
        cmd,
        Command::Key(_, false, ..)
            | Command::Button(_, false, ..)
            | Command::Mute(_)
            | Command::Reset
    )
}

enum Publish {
    Data(Vec<u8>, bool),
    Failed,
}
#[derive(Default)]
struct Queue {
    closed: bool,
    next: u64,
    barrier: Option<u64>,
    file_drop: bool,
    prepared: Option<Vec<u8>>,
    normal: VecDeque<Job>,
    acks: VecDeque<(u64, u64, Instant)>,
    pings: VecDeque<(u64, Instant, bool)>,
    pace: Pace,
}
#[derive(Default)]
struct State {
    queue: Mutex<Queue>,
    ready: Condvar,
    geometry: AtomicU64,
    max_ack_wait: AtomicU64,
}
pub struct Sender {
    state: Arc<State>,
    transfers: Option<Transfers>,
}
struct Transfers {
    prepare: SyncSender<(u64, Paths)>,
    publish: SyncSender<Publish>,
}
impl Transfers {
    fn start(
        state: &Arc<State>,
        prepare_fn: impl Fn(Paths) -> Result<Vec<u8>> + Send + 'static,
    ) -> Self {
        let (prepare, requests) = sync_channel::<(u64, Paths)>(1);
        let (publish, publications) = sync_channel(1);
        let s = state.clone();
        thread::spawn(move || {
            for (id, paths) in requests {
                if s.queue.lock().unwrap().closed {
                    break;
                }
                let result = prepare_fn(paths).and_then(|bytes| {
                    ensure!(
                        (1..=MAX_TRANSFER).contains(&bytes.len()),
                        "Invalid clipboard size"
                    );
                    Ok(bytes)
                });
                let mut q = s.queue.lock().unwrap();
                if q.closed {
                    break;
                }
                if q.barrier != Some(id) {
                    continue;
                }
                match result {
                    Ok(bytes) => q.prepared = Some(bytes),
                    Err(e) => {
                        q.barrier = None;
                        drop(q);
                        s.ready.notify_one();
                        clipboard::notify(&e.to_string());
                        continue;
                    }
                }
                s.ready.notify_one();
            }
        });
        let s = state.clone();
        thread::spawn(move || {
            for item in publications {
                if s.queue.lock().unwrap().closed {
                    break;
                }
                match item {
                    Publish::Data(bytes, drag) => {
                        if let Err(e) = clipboard::publish(bytes, drag) {
                            clipboard::notify(&e.to_string());
                        }
                    }
                    Publish::Failed => clipboard::notify("Mac could not accept the transfer"),
                }
            }
        });
        Self { prepare, publish }
    }
}
fn stalled() -> anyhow::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "frostlight input stalled").into()
}
impl Drop for Sender {
    fn drop(&mut self) {
        self.state.queue.lock().unwrap().closed = true;
        self.state.ready.notify_all();
    }
}
impl Sender {
    pub fn start(socket: &UnixStream, transfers: bool) -> Result<Self> {
        Self::with_prepare(socket, transfers, |paths| match paths {
            Some(files) => clipboard::files(&files),
            None => clipboard::local(),
        })
    }
    fn with_prepare(
        socket: &UnixStream,
        transfers: bool,
        prepare_fn: impl Fn(Paths) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<Self> {
        let mut wire = socket.try_clone()?;
        let state = Arc::<State>::default();
        let transfers = transfers.then(|| Transfers::start(&state, prepare_fn));
        let s = state.clone();
        thread::spawn(move || {
            if write_loop(&s, &mut wire).is_err() {
                let _ = wire.shutdown(Shutdown::Both);
            }
        });
        let tx = Self { state, transfers };
        if tx.transfers() {
            tx.send(Command::Clipboard)?;
        }
        Ok(tx)
    }
    pub fn transfers(&self) -> bool {
        self.transfers.is_some()
    }
    pub fn presented(&self, g: u64) {
        self.state.geometry.store(g, Ordering::Release);
    }
    pub fn max_ack_wait(&self) -> u64 {
        self.state.max_ack_wait.load(Ordering::Relaxed)
    }
    pub fn pong(&self, id: u64) {
        // The stream reader validates consecutive pong IDs.
        let mut q = self.state.queue.lock().unwrap();
        if let Some(&(pending, sent, uploading)) = q.pings.front()
            && pending == id
        {
            q.pings.pop_front();
            q.pace.observe(sent.elapsed(), uploading);
        }
    }
    pub fn ack(&self, id: u64, decode_us: u64) -> Result<()> {
        let mut q = self.state.queue.lock().unwrap();
        if q.acks.len() >= 16 {
            return Err(stalled());
        }
        q.acks.push_back((id, decode_us, Instant::now()));
        self.state.ready.notify_one();
        Ok(())
    }
    pub fn publish(&self, data: Vec<u8>, drag: bool) -> Result<()> {
        let Some(t) = &self.transfers else {
            return Ok(());
        };
        t.publish
            .try_send(Publish::Data(data, drag))
            .map_err(|_| stalled())
    }
    pub fn failed(&self) {
        if let Some(t) = &self.transfers {
            let _ = t.publish.try_send(Publish::Failed);
        }
    }
    pub fn send(&self, cmd: Command) -> Result<()> {
        self.enqueue(cmd, false)
    }
    pub fn focus_lost(&self, restored: bool) -> Result<()> {
        self.enqueue(Command::Reset, restored)
    }
    fn enqueue(&self, cmd: Command, restored: bool) -> Result<()> {
        let g = self.state.geometry.load(Ordering::Acquire);
        let mut q = self.state.queue.lock().unwrap();
        if cmd == Command::Reset && q.barrier.is_some() {
            // Preserve only an explicit drop back onto this window. Release
            // held controls immediately and discard typing in either case.
            let keep_drop = restored && q.file_drop;
            if !keep_drop {
                q.barrier = None;
                q.prepared = None;
            }
            let mut before_drop =
                keep_drop && q.normal.iter().any(|j| matches!(j, Job::Barrier(..)));
            q.normal.retain(|job| match job {
                Job::Input(Command::Mute(_), _) => true,
                Job::Input(Command::Focus, _) => before_drop,
                Job::Barrier(..) => {
                    before_drop = false;
                    keep_drop
                }
                _ => false,
            });
        }
        if matches!(cmd, Command::Move(..))
            && matches!(q.normal.back(),Some(Job::Input(Command::Move(..),last)) if *last==g)
        {
            q.normal.pop_back();
        }
        if q.normal.len() >= 512 {
            return Err(stalled());
        }
        // Release modifiers/buttons already held before a paste without
        // overtaking a matching press that is itself behind the barrier.
        if q.barrier.is_some() && urgent(cmd) {
            // Once the writer owns the barrier, append to the urgent prefix.
            let before = q
                .normal
                .iter()
                .position(|job| matches!(job, Job::Barrier(..)))
                .unwrap_or_else(|| {
                    q.normal
                        .iter()
                        .take_while(|job| matches!(job, Job::Input(c, _) if urgent(*c)))
                        .count()
                });
            let paired = q.normal.iter().skip(before).any(|job| match (cmd, job) {
                (Command::Key(k, ..), Job::Input(Command::Key(other, true, ..), _)) => k == *other,
                (Command::Button(b, ..), Job::Input(Command::Button(other, true, ..), _)) => {
                    b == *other
                }
                _ => false,
            });
            if !paired {
                q.normal.insert(before, Job::Input(cmd, g));
                self.state.ready.notify_one();
                return Ok(());
            }
        }
        q.normal.push_back(Job::Input(cmd, g));
        self.state.ready.notify_one();
        Ok(())
    }
    pub fn paste(&self, paths: Paths) -> Result<()> {
        let Some(t) = &self.transfers else {
            return Ok(());
        };
        let mut q = self.state.queue.lock().unwrap();
        if q.barrier.is_some() {
            self.failed();
            return Ok(());
        }
        if q.normal.len() >= 512 {
            return Err(stalled());
        }
        q.next += 1;
        let id = q.next;
        let file_drop = paths.is_some();
        t.prepare.try_send((id, paths)).map_err(|_| stalled())?;
        q.barrier = Some(id);
        q.file_drop = file_drop;
        q.normal.push_back(Job::Barrier(
            id,
            self.state.geometry.load(Ordering::Acquire),
        ));
        self.state.ready.notify_one();
        Ok(())
    }
}

// One 16 KiB chunk every 4 ms caps uploads near 33 Mbit/s. A slow
// heartbeat backs off quickly. Recover gradually toward that ceiling.
const MIN_GAP: Duration = Duration::from_millis(4);
struct Pace {
    idle: Option<Duration>,
    gap: Duration,
}
impl Default for Pace {
    fn default() -> Self {
        Self {
            idle: None,
            gap: MIN_GAP,
        }
    }
}
impl Pace {
    fn observe(&mut self, rtt: Duration, uploading: bool) {
        if !uploading {
            self.idle = Some(self.idle.map_or(rtt, |old| (old * 3 + rtt) / 4));
            return;
        }
        let extra = rtt.saturating_sub(self.idle.unwrap_or(Duration::from_millis(20)));
        if extra > Duration::from_millis(25) {
            self.gap = (self.gap * 2).min(Duration::from_millis(64));
        } else if self.gap > MIN_GAP && extra < Duration::from_millis(10) {
            self.gap = (self.gap * 3 / 4).max(MIN_GAP);
        }
    }
}

struct Transfer {
    id: u64,
    geometry: u64,
    bytes: Vec<u8>,
    offset: usize,
    last_write: Option<Instant>,
}

enum WriteOp {
    Done,
    TimedOut,
    Ping(u64),
    Ack(u64, u64, Instant),
    Input(Command, u64),
    Cancel(u64),
    Chunk,
    Commit(u64, u64),
    Wait(Duration),
}

fn next_write_op(
    q: &mut Queue,
    active: &mut Option<Transfer>,
    next_ping: Instant,
    ping: &mut u64,
) -> WriteOp {
    if q.closed {
        return WriteOp::Done;
    }
    let now = Instant::now();
    if now >= next_ping {
        if q.pings.len() >= 8 {
            return WriteOp::TimedOut;
        }
        *ping += 1;
        q.pings.push_back((*ping, now, active.is_some()));
        return WriteOp::Ping(*ping);
    }
    if let Some((id, us, start)) = q.acks.pop_front() {
        return WriteOp::Ack(id, us, start);
    }
    if active.as_ref().is_some_and(|t| q.barrier == Some(t.id))
        && matches!(q.normal.front(), Some(Job::Input(cmd, _)) if urgent(*cmd))
        && let Some(Job::Input(cmd, g)) = q.normal.pop_front()
    {
        return WriteOp::Input(cmd, g);
    }
    loop {
        if let Some(t) = active.as_ref() {
            if q.barrier != Some(t.id) {
                let id = t.id;
                let had_chunks = t.offset > 0;
                *active = None;
                if had_chunks {
                    return WriteOp::Cancel(id);
                }
                continue;
            }
            if t.offset < t.bytes.len() {
                if let Some(last) = t.last_write {
                    let deadline = (last + q.pace.gap).min(next_ping);
                    if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                        return WriteOp::Wait(wait);
                    }
                }
                return WriteOp::Chunk;
            }
            let (id, geometry) = (t.id, t.geometry);
            q.barrier = None;
            *active = None;
            return WriteOp::Commit(id, geometry);
        }
        match q.normal.pop_front() {
            Some(Job::Input(cmd, g)) => return WriteOp::Input(cmd, g),
            Some(Job::Barrier(id, geometry)) => {
                if q.barrier != Some(id) {
                    continue;
                }
                if let Some(bytes) = q.prepared.take() {
                    *active = Some(Transfer {
                        id,
                        geometry,
                        bytes,
                        offset: 0,
                        last_write: None,
                    });
                    continue;
                }
                q.normal.push_front(Job::Barrier(id, geometry));
                return WriteOp::Wait(next_ping.saturating_duration_since(Instant::now()));
            }
            None => return WriteOp::Wait(next_ping.saturating_duration_since(Instant::now())),
        }
    }
}

fn write_loop(s: &State, w: &mut UnixStream) -> io::Result<()> {
    let mut active: Option<Transfer> = None;
    let mut next_ping = Instant::now();
    let mut ping = 0u64;
    loop {
        let op = {
            let mut q = s.queue.lock().unwrap();
            let op = next_write_op(&mut q, &mut active, next_ping, &mut ping);
            if let WriteOp::Wait(wait) = op {
                drop(s.ready.wait_timeout(q, wait).unwrap());
                continue;
            }
            op
        };
        match op {
            WriteOp::Done => return Ok(()),
            WriteOp::TimedOut => return Err(io::ErrorKind::TimedOut.into()),
            WriteOp::Ping(id) => {
                writeln!(w, "PING {id}")?;
                next_ping = Instant::now() + Duration::from_secs(1);
            }
            WriteOp::Ack(id, us, start) => {
                s.max_ack_wait
                    .fetch_max(start.elapsed().as_micros() as u64, Ordering::Relaxed);
                writeln!(w, "A {id} {us}")?;
            }
            WriteOp::Input(cmd, g) => writeln!(w, "I {g} {cmd}")?,
            WriteOp::Cancel(id) => writeln!(w, "CANCEL {id}")?,
            WriteOp::Chunk => {
                let t = active.as_mut().unwrap();
                let data = &t.bytes[t.offset..];
                let len = data.len().min(CHUNK);
                writeln!(w, "X {} {} {} {len}", t.id, t.bytes.len(), t.offset)?;
                w.write_all(&data[..len])?;
                t.offset += len;
                t.last_write = Some(Instant::now());
            }
            WriteOp::Commit(id, geometry) => writeln!(w, "COMMIT {id} {geometry}")?,
            WriteOp::Wait(_) => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::line;
    use std::io::{BufReader, Read};

    #[test]
    fn delayed_paste_does_not_starve_feedback() -> Result<()> {
        let (socket, peer) = UnixStream::pair()?;
        peer.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut reader = BufReader::new(peer);
        let (release, ready) = sync_channel(1);
        let n = 128 * CHUNK;
        let tx = Sender::with_prepare(&socket, true, move |_| {
            ready.recv_timeout(Duration::from_secs(4))?;
            Ok(vec![0x5a; n])
        })?;
        let start = Instant::now();
        tx.presented(7);
        tx.paste(None)?;
        tx.send(Command::Key(1, true, false, 0))?;
        tx.send(Command::Key(1, false, false, 0))?;
        tx.ack(1, 34)?;
        let mut text = String::new();
        let mut prep_ack = false;
        let mut transfer_ack = false;
        let mut ping_during = false;
        let mut count = 0;
        let mut committed = false;
        let mut transfer_started = None;
        loop {
            line(&mut reader, &mut text)?;
            match text.as_str() {
                "I 0 C" | "I 7 C" => {}
                "PING 1" => tx.pong(1),
                "A 1 34" => {
                    assert_eq!(count, 0);
                    prep_ack = true;
                }
                "PING 2" => {
                    assert!(prep_ack);
                    eprintln!("prep ACK received, ping 2 at {:?}", start.elapsed());
                    tx.pong(2);
                    release.send(())?;
                }
                "PING 3" => {
                    assert!(count > 0 && count < n);
                    ping_during = true;
                    tx.pong(3);
                    eprintln!("ping 3 after {count} bytes at {:?}", start.elapsed());
                }
                "A 2 56" => {
                    assert!(count > 0 && count < n);
                    transfer_ack = true;
                    eprintln!("transfer ACK after {count} bytes at {:?}", start.elapsed());
                }
                "COMMIT 1 7" => {
                    assert_eq!(count, n);
                    assert!(transfer_ack && ping_during);
                    committed = true;
                }
                "I 7 K 1 1 0 0" => {
                    assert!(committed);
                    line(&mut reader, &mut text)?;
                    assert_eq!(text, "I 7 K 1 0 0 0");
                    break;
                }
                _ => {
                    assert_eq!(text, format!("X 1 {n} {count} {CHUNK}"));
                    let mut data = [0; CHUNK];
                    reader.read_exact(&mut data)?;
                    assert!(data.iter().all(|&x| x == 0x5a));
                    if count == 0 {
                        transfer_started = Some(Instant::now());
                        tx.ack(2, 56)?;
                    }
                    count += CHUNK;
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        eprintln!(
            "commit before typing, {count} bytes in {:?}, max ACK wait {} us",
            transfer_started.unwrap().elapsed(),
            tx.max_ack_wait()
        );
        Ok(())
    }

    #[test]
    fn refocus_preserves_only_explicit_drops() -> Result<()> {
        for (file, restored) in [(true, true), (true, false), (false, true)] {
            let (socket, peer) = UnixStream::pair()?;
            peer.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut reader = BufReader::new(peer);
            let (release, gate) = sync_channel(1);
            let tx = Sender::with_prepare(&socket, true, move |_| {
                gate.recv()?;
                Ok(vec![42])
            })?;
            let mut buf = String::new();
            line(&mut reader, &mut buf)?;
            assert_eq!(buf, "PING 1");
            line(&mut reader, &mut buf)?;
            assert_eq!(buf, "I 0 C");
            tx.presented(7);
            tx.paste(file.then(|| vec!["image.png".into()]))?;
            tx.send(Command::Key(2, true, false, 0))?;
            tx.focus_lost(restored)?;
            line(&mut reader, &mut buf)?;
            assert_eq!(buf, "I 7 R 0 0 0 0");
            tx.send(Command::Focus)?;
            release.send(())?;
            if file && restored {
                line(&mut reader, &mut buf)?;
                assert_eq!(buf, "X 1 1 0 1");
                let mut byte = [0];
                reader.read_exact(&mut byte)?;
                assert_eq!(byte, [42]);
                line(&mut reader, &mut buf)?;
                assert_eq!(buf, "COMMIT 1 7");
            }
            line(&mut reader, &mut buf)?;
            assert_eq!(buf, "I 7 F");
        }
        Ok(())
    }

    #[test]
    fn reset_abandons_pending_paste() -> Result<()> {
        let (socket, peer) = UnixStream::pair()?;
        peer.set_read_timeout(Some(Duration::from_secs(1)))?;
        let mut reader = BufReader::new(peer);
        let (_hold, gate) = sync_channel::<()>(1);
        let tx = Sender::with_prepare(&socket, true, move |_| {
            let _ = gate.recv();
            Ok(vec![1])
        })?;
        let mut buf = String::new();
        line(&mut reader, &mut buf)?;
        assert_eq!(buf, "PING 1");
        line(&mut reader, &mut buf)?;
        assert_eq!(buf, "I 0 C");
        tx.presented(7);
        tx.paste(None)?;
        tx.send(Command::Key(2, true, false, 0))?;
        tx.send(Command::Key(2, false, false, 0))?;
        tx.send(Command::Key(55, false, false, 0))?;
        line(&mut reader, &mut buf)?;
        assert_eq!(buf, "I 7 K 55 0 0 0");
        tx.send(Command::Reset)?;
        line(&mut reader, &mut buf)?;
        assert_eq!(buf, "I 7 R 0 0 0 0");
        Ok(())
    }
}

#[cfg(test)]
mod pacing_tests;
