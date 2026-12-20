// One worker per stream. No queue lock is held while writing to SSH's bridge.
use super::{WIRE, frostlightPrivacyReady};
use crate::protocol::{MAX_TRANSFER, wire::*};
use std::{
    collections::VecDeque,
    io::{self, Write},
    net::Shutdown,
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) static OUTPUT: OnceLock<Output> = OnceLock::new();
pub(super) static GEOMETRY: AtomicU64 = AtomicU64::new(1);
#[unsafe(no_mangle)]
extern "C" fn frostlightGeometryChanged() {
    GEOMETRY.fetch_add(1, Ordering::SeqCst);
}
#[unsafe(no_mangle)]
extern "C" fn frostlightGeometry() -> u64 {
    GEOMETRY.load(Ordering::SeqCst)
}

struct Flight {
    id: u64,
    sent: Instant,
    queued_us: u64,
    bytes: u32,
}

pub(super) struct Feedback {
    pub ack_us: u64,
    pub decode_us: u64,
    pub queued_us: u64,
    pub bytes: u32,
}

struct Packet {
    h: Header,
    data: Vec<u8>,
    created: Instant,
}
#[derive(Default)]
struct Queue {
    items: VecDeque<Packet>,
    bytes: usize,
    bulk: bool,
    media_chunks: usize,
    seq: u64,
    audio: u64,
    frame: u64,
    in_flight: VecDeque<Flight>,
}
impl Queue {
    fn next(&mut self) -> Option<Packet> {
        let index = self
            .items
            .iter()
            .enumerate()
            .min_by_key(|(_, p)| match p.h.kind {
                AUDIO | PONG | NAK | BLOCKED | CHILD_WINDOW => 0,
                CLIP | DRAG if self.media_chunks >= 8 => 1,
                CLIP | DRAG => 3,
                _ => 2,
            })?
            .0;
        let p = self.items.remove(index)?;
        if matches!(p.h.kind, CLIP | DRAG) {
            self.media_chunks = 0;
        } else {
            self.media_chunks += 1;
        }
        Some(p)
    }
    fn push(&mut self, mut h: Header, data: Vec<u8>) -> bool {
        // Bulk has its own single-transfer budget and cannot evict media.
        if matches!(h.kind, CLIP | DRAG) {
            if self.bulk || data.len() > MAX_TRANSFER {
                return false;
            }
            self.bulk = true;
        } else {
            if self.items.len() >= 64 || self.bytes + data.len() > 2 * VIDEO_LIMIT {
                return false;
            }
            self.bytes += data.len();
        }
        match h.kind {
            VIDEO => {
                self.frame += 1;
                h.id = self.frame;
            }
            AUDIO => {
                self.audio += 1;
                h.id = self.audio;
            }
            PONG => {}
            _ => {
                self.seq += 1;
                h.id = self.seq;
            }
        }
        h.total = data.len();
        self.items.push_back(Packet {
            h,
            data,
            created: Instant::now(),
        });
        true
    }
}

pub(super) struct Output {
    pub private: bool,
    pub view: bool,
    started: AtomicBool,
    ack_us: AtomicU64,
    queue: Mutex<Queue>,
    ready: Condvar,
    writing: Mutex<()>,
}
impl Output {
    pub(super) fn new(private: bool, view: bool) -> Self {
        Self {
            private,
            view,
            started: AtomicBool::new(false),
            ack_us: AtomicU64::new(0),
            queue: Mutex::default(),
            ready: Condvar::new(),
            writing: Mutex::new(()),
        }
    }
    pub fn start(private: bool, view: bool) -> io::Result<()> {
        let socket = WIRE.get().unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(2)))?;
        let out = OUTPUT.get_or_init(|| Self::new(private, view));
        thread::Builder::new().name("wire".into()).spawn(move || {
            if out.write_loop(socket).is_err() {
                let _ = socket.shutdown(Shutdown::Both);
            }
        })?;
        Ok(())
    }

    fn write_loop(&self, mut socket: &UnixStream) -> io::Result<()> {
        loop {
            let mut q = self.queue.lock().unwrap();
            while q.items.is_empty() {
                q = self.ready.wait(q).unwrap();
            }
            let mut p = q.next().unwrap();
            if p.h.kind == VIDEO && p.h.offset == 0 {
                let sent = Instant::now();
                q.in_flight.push_back(Flight {
                    id: p.h.id,
                    sent,
                    queued_us: sent.duration_since(p.created).as_micros() as u64,
                    bytes: p.h.total as u32,
                });
            }
            drop(q);
            let h = &mut p.h;
            h.len = (h.total - h.offset).min(CHUNK);
            h.wait_us = p.created.elapsed().as_micros().min(u32::MAX as u128) as u32;
            {
                let _guard = self.writing.lock().unwrap();
                socket.write_all(&h.bytes())?;
                socket.write_all(&p.data[h.offset..h.offset + h.len])?;
            }
            h.offset += h.len;
            let mut q = self.queue.lock().unwrap();
            if h.offset < h.total {
                q.items.push_front(p);
            } else if matches!(h.kind, CLIP | DRAG) {
                q.bulk = false;
            } else {
                q.bytes -= h.total;
            }
        }
    }

    pub fn ack(&self, id: u64, decode_us: u64) -> Option<Feedback> {
        let mut q = self.queue.lock().unwrap();
        if q.in_flight.front()?.id != id {
            return None;
        }
        let frame = q.in_flight.pop_front()?;
        let ack_us = frame.sent.elapsed().as_micros() as u64;
        self.ack_us.store(ack_us, Ordering::Relaxed);
        Some(Feedback {
            ack_us,
            // Decode is a duration inside the host-measured ACK interval.
            decode_us: decode_us.min(ack_us),
            queued_us: frame.queued_us,
            bytes: frame.bytes,
        })
    }
    pub fn pong(&self, id: u64) {
        self.enqueue(
            Header {
                kind: PONG,
                id,
                time_us: self.ack_us.load(Ordering::Relaxed),
                ..Default::default()
            },
            &[],
        );
    }
    pub(super) fn enqueue(&self, h: Header, data: &[u8]) {
        let bytes = data.to_vec();
        if self.queue.lock().unwrap().push(h, bytes) {
            self.ready.notify_one();
        } else if matches!(h.kind, CLIP | DRAG) {
            self.send(b"NAK1");
        } else {
            // Never silently discard encoded reference frames or ACKs.
            let _ = WIRE.get().unwrap().shutdown(Shutdown::Both);
        }
    }

    // Native callers may exit immediately after CHOOSE, END or ERROR.
    // One nonblocking syscall, never wait behind a writer or splice a packet.
    fn immediate(&self, data: &[u8]) {
        unsafe extern "C" {
            fn send(fd: i32, buf: *const u8, len: usize, flags: i32) -> isize;
        }
        const MSG_DONTWAIT: i32 = 0x80; // Darwin <sys/socket.h>
        let s = WIRE.get().unwrap();
        let Ok(_guard) = self.writing.try_lock() else {
            return;
        };
        if unsafe { send(s.as_raw_fd(), data.as_ptr(), data.len(), MSG_DONTWAIT) }
            != data.len() as isize
        {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
    pub fn send(&self, data: &[u8]) {
        if let Some(rest) = data.strip_prefix(b"READY ") {
            let protected = unsafe { frostlightPrivacyReady() };
            if protected != self.private {
                self.immediate(b"FAIL2 privacy Protection state mismatch\n");
                let _ = WIRE.get().unwrap().shutdown(Shutdown::Both);
                return;
            }
            self.immediate(
                format!(
                    "{CAPS} {} {}\n",
                    String::from_utf8_lossy(rest).trim(),
                    u8::from(protected)
                )
                .as_bytes(),
            );
            self.started.store(true, Ordering::Release);
            return;
        }
        if data.starts_with(b"TARGET\t") || data == b"CHOOSE\n" {
            self.immediate(data);
            return;
        }
        if data.starts_with(b"ERROR ") || data == b"END1" {
            let mut msg = Vec::new();
            let kind = if data == b"END1" {
                END
            } else {
                let text = String::from_utf8_lossy(&data[6..]);
                let code = if text.contains("Wake and unlock") {
                    "locked"
                } else if text.starts_with("Mac display is asleep")
                    || text.starts_with("macOS could not start display capture. Wake")
                {
                    "asleep"
                } else if self.private {
                    "privacy"
                } else {
                    "failed"
                };
                msg = format!(
                    "{code} {}\n",
                    text.trim()
                        .replace(['\r', '\n'], " ")
                        .chars()
                        .take(116)
                        .collect::<String>()
                )
                .into_bytes();
                ERROR
            };
            let mut packet = if self.started.load(Ordering::Acquire) {
                Header {
                    kind,
                    len: msg.len(),
                    total: msg.len(),
                    ..Default::default()
                }
                .bytes()
                .to_vec()
            } else {
                b"FAIL2 ".to_vec()
            };
            packet.extend(msg);
            self.immediate(&packet);
            return;
        }
        let Some(tag) = data.get(..4) else { return };
        if matches!(tag, b"CUR2" | b"NAK1" | b"blk2" | b"win2") {
            let kind = match tag {
                b"NAK1" => NAK,
                b"blk2" => BLOCKED,
                b"win2" => CHILD_WINDOW,
                _ => CURSOR,
            };
            self.enqueue(
                Header {
                    kind,
                    ..Default::default()
                },
                &data[4..],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_writer_deadline_and_ack_order() {
        let (socket, _blocked) = UnixStream::pair().unwrap();
        socket
            .set_write_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let out = Output::new(false, false);
        out.enqueue(
            Header {
                kind: VIDEO,
                ..Default::default()
            },
            &vec![1; 4 * 1024 * 1024],
        );
        let start = Instant::now();
        assert!(out.write_loop(&socket).is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(out.ack(2, 0).is_none());
        let feedback = out.ack(1, u64::MAX).unwrap();
        assert_eq!(feedback.bytes, 4 * 1024 * 1024);
        assert_eq!(feedback.decode_us, feedback.ack_us);
        assert!(out.ack(1, 0).is_none());
    }
    #[test]
    fn bounded_priority() {
        let mut q = Queue::default();
        let packet = |kind| Header {
            kind,
            ..Default::default()
        };
        assert!(q.push(packet(CLIP), vec![1; 10]));
        assert!(!q.push(packet(CLIP), vec![1; 10]));
        assert!(q.push(packet(VIDEO), vec![2; 10]));
        assert!(q.push(packet(AUDIO), vec![3; 10]));
        for k in [AUDIO, VIDEO, CLIP] {
            assert_eq!(q.next().unwrap().h.kind, k);
        }
        q.bytes = 2 * VIDEO_LIMIT;
        assert!(!q.push(packet(VIDEO), vec![1]));
    }
}
