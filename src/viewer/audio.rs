use super::display::error;
use anyhow::{Result, ensure};
use sdl3_sys::everything::*;
#[cfg(target_os = "linux")]
use std::os::{
    linux::net::SocketAddrExt,
    unix::net::{SocketAddr, UnixDatagram},
};
#[cfg(target_os = "macos")]
use std::{fs::File, os::unix::fs::OpenOptionsExt, path::PathBuf};
use std::{
    collections::VecDeque,
    ffi::c_void,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// All windows of a Mac app carry the same mix. Hold one playback slot per
// remote app across viewer processes, automatically released even on a crash.
#[cfg(target_os = "linux")]
struct PlaybackSlot {
    address: SocketAddr,
    owner: Option<UnixDatagram>,
    retry: Instant,
}
#[cfg(target_os = "linux")]
impl PlaybackSlot {
    fn new(machine: &str, pid: i32) -> std::io::Result<Self> {
        Ok(Self {
            address: SocketAddr::from_abstract_name(format!("beam.{machine}.audio.{pid}"))?,
            owner: None,
            retry: Instant::now(),
        })
    }
    fn acquire(&mut self) -> bool {
        if self.owner.is_none() && Instant::now() >= self.retry {
            self.owner = UnixDatagram::bind_addr(&self.address).ok();
            self.retry = Instant::now() + Duration::from_millis(200);
        }
        self.owner.is_some()
    }
}

#[cfg(target_os = "macos")]
struct PlaybackSlot {
    path: PathBuf,
    owner: Option<File>,
    retry: Instant,
}
#[cfg(target_os = "macos")]
impl PlaybackSlot {
    fn new(machine: &str, pid: i32) -> std::io::Result<Self> {
        let dir = crate::settings::runtime_dir()
            .map_err(std::io::Error::other)?
            .join("frostlight-audio");
        use std::os::unix::fs::DirBuilderExt;
        if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&dir)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        Ok(Self {
            path: dir.join(format!("beam.{machine}.audio.{pid}.lock")),
            owner: None,
            retry: Instant::now(),
        })
    }
    fn acquire(&mut self) -> bool {
        if self.owner.is_none() && Instant::now() >= self.retry {
            self.retry = Instant::now() + Duration::from_millis(200);
            if let Ok(file) = File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .mode(0o600)
                .open(&self.path)
                && file.try_lock().is_ok()
            {
                self.owner = Some(file);
            }
        }
        self.owner.is_some()
    }
}

const PACKET: usize = 960; // 20 ms at 48 kHz
const FADE: usize = 96; // 2 ms
type Frame = [f32; 2];

// Video and audio share an ordered SSH stream. Keep one packet of slack
// for late reads, and let the device pull only what it needs each cycle.
struct Playout {
    queue: VecDeque<Frame>,
    gain: usize,
    active: bool,
    starved: u64,
    trimmed: u64,
}

impl Playout {
    fn new() -> Self {
        Self {
            queue: VecDeque::with_capacity(4 * PACKET),
            gain: FADE,
            active: false,
            starved: 0,
            trimmed: 0,
        }
    }

    fn push(&mut self, pcm: &[f32]) {
        self.active = true;
        let starting = self.queue.is_empty();
        if starting {
            self.queue.resize(PACKET, [0.; 2]);
            self.gain = FADE;
        }
        let start = self.queue.len();
        self.queue.extend(pcm.as_chunks::<2>().0);
        if starting {
            for i in 0..FADE.min(pcm.len() / 2) {
                self.queue[start + i] = self.queue[start + i].map(|x| x * i as f32 / FADE as f32);
            }
        }
        // A large burst means stale audio. Splice the current playback
        // position into the newest 40 ms instead of clearing the stream.
        if self.queue.len() > 3 * PACKET {
            let skip = self.queue.len() - 2 * PACKET;
            for i in 0..FADE {
                let old = self.queue[i];
                let new = &mut self.queue[skip + i];
                let mix = i as f32 / FADE as f32;
                for c in 0..2 {
                    new[c] = old[c] + mix * (new[c] - old[c]);
                }
            }
            self.queue.drain(..skip);
            self.trimmed += skip as u64;
        }
    }

    fn silence(&mut self) {
        self.active = false;
        self.queue.clear();
    }

    #[cfg(test)]
    fn pull(&mut self, out: &mut [Frame]) -> usize {
        self.pull_requested(out, out.len())
    }

    // Account for the entire remaining device request if this chunk runs dry.
    fn pull_requested(&mut self, out: &mut [Frame], remaining: usize) -> usize {
        let count = out.len().min(self.queue.len());
        if self.active && count < out.len() {
            self.starved += (remaining - count) as u64;
        }
        for frame in &mut out[..count] {
            *frame = self.queue.pop_front().unwrap();
            // Ramp to zero before starvation. If data arrives mid-fade,
            // ramp back from the current level without a discontinuity.
            self.gain = (self.gain + 1).min(FADE).min(self.queue.len());
            if self.gain < FADE {
                *frame = frame.map(|x| x * self.gain as f32 / FADE as f32);
            }
        }
        count
    }
}

// SDL holds its stream lock during this callback. The shared queue lives
// until SDL_DestroyAudioStream returns. Never hold its mutex while calling SDL.
unsafe extern "C" fn feed(user: *mut c_void, stream: *mut SDL_AudioStream, bytes: i32, _: i32) {
    let playout = unsafe { &*user.cast::<Mutex<Playout>>() };
    let mut needed = (bytes.max(0) as usize).div_ceil(size_of::<Frame>());
    let mut out = [[0.; 2]; PACKET];
    while needed > 0 {
        let Ok(mut guard) = playout.lock() else {
            return;
        };
        let requested = needed.min(PACKET);
        let count = guard.pull_requested(&mut out[..requested], needed);
        drop(guard);
        if count == 0
            || !unsafe {
                SDL_PutAudioStreamData(
                    stream,
                    out.as_ptr().cast(),
                    (count * size_of::<Frame>()) as i32,
                )
            }
        {
            break;
        }
        if count < requested {
            break;
        }
        needed -= count;
    }
}

pub struct Audio {
    playout: Arc<Mutex<Playout>>,
    stream: *mut SDL_AudioStream,
    decoder: opus::Decoder,
    muted: bool,
    slot: Option<PlaybackSlot>,
}
// SDL's audio stream API supports calls from any thread. The shared mutex
// also orders mute/clear with decode/queue so stale samples cannot leak.
unsafe impl Send for Audio {}
impl Drop for Audio {
    fn drop(&mut self) {
        unsafe {
            if !self.stream.is_null() {
                SDL_DestroyAudioStream(self.stream);
            }
            // Balance each open, including failed device opens on reconnect.
            SDL_QuitSubSystem(SDL_INIT_AUDIO);
        }
    }
}
impl Audio {
    pub fn open(machine: &str, muted: bool, app: Option<i32>) -> Result<Self> {
        let slot = app.map(|pid| PlaybackSlot::new(machine, pid)).transpose()?;
        let decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
        let spec = SDL_AudioSpec {
            format: SDL_AUDIO_F32,
            channels: 2,
            freq: 48000,
        };
        let playout = Arc::new(Mutex::new(Playout::new()));
        unsafe {
            SDL_SetHintWithPriority(
                SDL_HINT_AUDIO_DEVICE_SAMPLE_FRAMES,
                c"256".as_ptr(),
                SDL_HINT_DEFAULT,
            );
            ensure!(SDL_InitSubSystem(SDL_INIT_AUDIO), error());
            let stream = SDL_OpenAudioDeviceStream(
                SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
                &spec,
                Some(feed),
                Arc::as_ptr(&playout).cast_mut().cast(),
            );
            let audio = Self {
                stream,
                playout,
                decoder,
                slot,
                muted,
            };
            ensure!(
                !stream.is_null() && SDL_ResumeAudioStreamDevice(stream),
                error()
            );
            Ok(audio)
        }
    }
    /// Cumulative stereo sample frames at 48 kHz, excluding startup and mute.
    pub fn metrics(&self) -> (u64, u64) {
        let p = self.playout.lock().unwrap();
        (p.starved, p.trimmed)
    }
    pub fn toggle(&mut self) -> bool {
        self.muted = !self.muted;
        if self.muted {
            if let Some(slot) = &mut self.slot {
                slot.owner = None;
            }
            self.playout.lock().unwrap().silence();
            let _ = self.decoder.reset_state();
            unsafe {
                SDL_ClearAudioStream(self.stream);
            }
        }
        self.muted
    }
    pub fn play(&mut self, data: &[u8]) {
        if self.muted || self.slot.as_mut().is_some_and(|slot| !slot.acquire()) {
            return;
        }
        let mut pcm = [0f32; PACKET * 2];
        let Ok(frames) = self.decoder.decode_float(data, &mut pcm, false) else {
            return;
        };
        self.playout.lock().unwrap().push(&pcm[..frames * 2]);
    }
}

#[test]
fn one_player_per_app() {
    let pid = -(std::process::id() as i32);
    let mut a = PlaybackSlot::new("a", pid).unwrap();
    let mut b = PlaybackSlot::new("a", pid).unwrap();
    assert!(a.acquire());
    assert!(!b.acquire());
    assert!(PlaybackSlot::new("b", pid).unwrap().acquire());
    assert!(PlaybackSlot::new("a", pid - 1).unwrap().acquire());
    drop(a);
    // Concurrent test subprocesses can briefly inherit the fd until exec.
    let deadline = Instant::now() + Duration::from_secs(1);
    while !b.acquire() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

// Model a device pulling 5 ms at a time while video delays some AUD1
// packets by 15 ms. The old SDL push queue had no reserve.
#[test]
fn jitter_and_bursts() {
    let mut audio = Playout::new();
    let mut old = 0usize;
    let mut gaps = [0, 0];
    let mut out = [[0.; 2]; 240];
    let mut peak = [0, 0];
    for tick in 0..400 {
        let packet = tick / 4;
        let delay = if packet % 4 == 1 { 3 } else { 0 };
        if tick % 4 == delay {
            if old > 4 * PACKET {
                old = 0;
            }
            old += PACKET;
            audio.push(&[0.5; PACKET * 2]);
        }
        peak[0] = peak[0].max(old);
        peak[1] = peak[1].max(audio.queue.len());
        gaps[0] += out.len() - old.min(out.len());
        old = old.saturating_sub(out.len());
        gaps[1] += out.len() - audio.pull(&mut out);
        if tick > 4 {
            assert!(out.iter().all(|&f| f == [0.5; 2]));
        }
    }
    assert_eq!(gaps, [720, 0]);
    assert_eq!(peak, [1680, 1920]);

    // A long stall drains cleanly to zero, then a catch-up burst
    // replaces stale audio without a full-scale jump.
    while audio.pull(&mut out) != 0 {}
    assert_eq!(out.last(), Some(&[0.; 2]));
    for i in 0..12 {
        audio.push(&[if i < 2 { 1. } else { -1. }; PACKET * 2]);
        assert!(audio.queue.len() <= 3 * PACKET);
    }
    assert_eq!(audio.pull(&mut out), out.len());
    assert_eq!(out[0], [0.; 2]);
    assert_eq!(out[FADE], [-1.; 2]);
    assert!(out.windows(2).all(|p| (p[0][0] - p[1][0]).abs() < 0.06));
}

#[test]
fn splice_and_partial_underrun() {
    let mut audio = Playout::new();
    let mut out = [[0.; 2]; PACKET];
    audio.push(&[1.; PACKET * 2]);
    audio.pull(&mut out);
    audio.pull(&mut out[..FADE]);
    audio.push(&[1.; PACKET * 2]);
    audio.push(&[-1.; PACKET * 2]);
    audio.push(&[-1.; PACKET * 2]);
    assert_eq!(audio.queue.len(), 2 * PACKET);
    audio.pull(&mut out);
    assert_eq!(out[0], [1.; 2]);
    assert_eq!(out[FADE], [-1.; 2]);
    assert!(out.windows(2).all(|p| (p[0][0] - p[1][0]).abs() < 0.022));
    audio.pull(&mut out[..PACKET - FADE / 2]);
    audio.push(&[-1.; PACKET * 2]);
    audio.pull(&mut out);
    assert!((out[0][0] + 0.5).abs() < 0.011);
    assert_eq!(out[FADE], [-1.; 2]);
}

#[test]
fn counts_missing_and_trimmed_stereo_frames() {
    let mut p = Playout::new();
    let mut out = [[0.; 2]; PACKET];
    p.pull(&mut out);
    assert_eq!(p.starved, 0);
    p.push(&[1.; 160]);
    p.pull(&mut out);
    assert_eq!(p.pull_requested(&mut out, PACKET + 200), 80);
    assert_eq!(p.starved, (PACKET + 120) as u64);
    p.pull(&mut out[..20]);
    for _ in 0..3 {
        p.push(&[1.; PACKET * 2]);
    }
    p.silence();
    p.pull(&mut out);
    assert_eq!(p.starved, (PACKET + 140) as u64);
    assert_eq!(p.trimmed, (2 * PACKET) as u64);
}
