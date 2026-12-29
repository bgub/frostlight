use crate::protocol::{Size, wire::VIDEO_LIMIT};
use anyhow::{Context, Result, ensure};
use sdl3_sys::everything::{
    SDL_COLORSPACE_YUV_DEFAULT, SDL_Colorspace, SDL_PIXELFORMAT_IYUV, SDL_PIXELFORMAT_NV12,
    SDL_PixelFormat, SDL_Renderer, SDL_Texture,
};
use std::{
    ffi::c_void,
    ptr::{NonNull, null_mut},
};

type Ptr = *mut c_void;
unsafe extern "C" {
    #[cfg(test)]
    fn frostlight_same_picture(a: Ptr, b: Ptr) -> bool;
    fn frostlight_codec_abi() -> bool;
    fn frostlight_decoder(vaapi: bool) -> Ptr;
    fn avcodec_free_context(ctx: *mut Ptr);
    fn av_packet_alloc() -> Ptr;
    fn av_packet_clone(packet: Ptr) -> Ptr;
    fn av_packet_free(pkt: *mut Ptr);
    fn av_frame_alloc() -> Ptr;
    fn av_frame_free(frame: *mut Ptr);
    fn frostlight_packet(pkt: Ptr, len: i32) -> *mut u8;
    fn avcodec_send_packet(ctx: Ptr, pkt: Ptr) -> i32;
    fn frostlight_receive(
        ctx: Ptr,
        frame: Ptr,
        drm: *mut Ptr,
        w: *mut i32,
        h: *mut i32,
        color: *mut SDL_Colorspace,
    ) -> i32;
    fn frostlight_frame_is_nv12(frame: Ptr) -> bool;
    fn frostlight_dmabuf_init(renderer: *mut SDL_Renderer) -> Ptr;
    fn frostlight_dmabuf_free(dmabuf: Ptr);
    fn frostlight_dmabuf_import(
        dmabuf: Ptr,
        renderer: *mut SDL_Renderer,
        texture: *mut SDL_Texture,
        drm: Ptr,
    ) -> bool;
    fn frostlight_upload(texture: *mut SDL_Texture, frame: Ptr) -> bool;
}

pub struct Dmabuf(Ptr);
impl Dmabuf {
    pub unsafe fn new(renderer: *mut SDL_Renderer) -> Option<Self> {
        let ptr = unsafe { frostlight_dmabuf_init(renderer) };
        (!ptr.is_null()).then_some(Self(ptr))
    }
}
impl Drop for Dmabuf {
    fn drop(&mut self) {
        unsafe { frostlight_dmabuf_free(self.0) }
    }
}

pub struct Frame {
    raw: Ptr,
    drm: Ptr,
    pub size: Size,
    pub color: SDL_Colorspace,
}
// A published AVFrame owns its own buffer references. Only the receiving
// thread can use the frame, and FFmpeg's buffer refcounts are thread-safe.
unsafe impl Send for Frame {}
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe {
            av_frame_free(&mut self.drm);
            av_frame_free(&mut self.raw);
        }
    }
}
impl Frame {
    pub fn pixel_format(&self) -> SDL_PixelFormat {
        if unsafe { frostlight_frame_is_nv12(self.raw) } {
            SDL_PIXELFORMAT_NV12
        } else {
            SDL_PIXELFORMAT_IYUV
        }
    }
    pub fn has_dmabuf(&self) -> bool {
        !self.drm.is_null()
    }
    pub unsafe fn import_dmabuf(
        &self,
        dmabuf: &Dmabuf,
        renderer: *mut SDL_Renderer,
        texture: *mut SDL_Texture,
    ) -> bool {
        unsafe { frostlight_dmabuf_import(dmabuf.0, renderer, texture, self.drm) }
    }
    pub unsafe fn upload(&self, texture: *mut SDL_Texture) -> bool {
        unsafe { frostlight_upload(texture, self.raw) }
    }
}
// Retain compressed references, never decoded pictures. The host repeats SPS
// and PPS with each IDR and sends at most 600 packets per closed GOP.
const MAX_GOP: usize = 600;
const MAX_HISTORY: usize = 32 * 1024 * 1024;

struct Packet(Ptr);
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { av_packet_free(&mut self.0) }
    }
}

fn avd_available(root: &std::path::Path) -> bool {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry.file_name().as_encoded_bytes().starts_with(b"video")
                && std::fs::read_to_string(entry.path().join("name"))
                    .is_ok_and(|s| s.trim() == "avd")
        })
}

// Annex B escaping prevents a start code inside a payload. An IDR without
// parameter sets is not an independent replay point.
fn restart_point(data: &[u8]) -> bool {
    let mut sps = false;
    let mut pps = false;
    for n in data.windows(4) {
        if n[..3] != [0, 0, 1] {
            continue;
        }
        match n[3] & 31 {
            7 => sps = true,
            8 => pps = true,
            5 => return sps && pps,
            1..=4 => return false,
            _ => {}
        }
    }
    false
}

pub struct Decoder {
    ctx: Ptr,
    packet: Packet,
    vaapi: bool,
    reported: Option<Size>,
    history: Vec<Packet>,
    bytes: usize,
    replayable: bool,
    #[cfg(test)]
    fail_next_hw: bool,
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { avcodec_free_context(&mut self.ctx) }
    }
}
impl Decoder {
    pub fn new() -> Result<Self> {
        let vaapi = match std::env::var("FROSTLIGHT_DECODER").as_deref() {
            Ok("software") => false,
            Ok("vaapi") => true,
            _ => avd_available(std::path::Path::new("/sys/class/video4linux")),
        };
        Self::open(vaapi)
    }
    pub(super) fn open(vaapi: bool) -> Result<Self> {
        ensure!(
            unsafe { frostlight_codec_abi() },
            "FFmpeg libraries do not match the headers used to build Frostlight"
        );
        let ctx = unsafe { frostlight_decoder(vaapi) };
        if ctx.is_null() && vaapi {
            eprintln!("VAAPI unavailable, using software H.264");
            return Self::open(false);
        }
        ensure!(
            !ctx.is_null(),
            "FFmpeg native h264 decoder unavailable. Install matching libavcodec and libavutil with the native h264 decoder enabled. OpenH264 alone cannot provide low-delay playback."
        );
        let decoder = Self {
            ctx,
            packet: Packet(unsafe { av_packet_alloc() }),
            vaapi,
            reported: None,
            history: Vec::new(),
            bytes: 0,
            replayable: true,
            #[cfg(test)]
            fail_next_hw: false,
        };
        ensure!(!decoder.packet.0.is_null(), "allocating H.264 packet");
        Ok(decoder)
    }
    pub fn decode(&mut self, data: &[u8]) -> Result<Frame> {
        let len = data.len();
        ensure!(
            (1..=VIDEO_LIMIT).contains(&len),
            "Invalid frame length {len}"
        );
        let ptr = NonNull::new(unsafe { frostlight_packet(self.packet.0, len as i32) })
            .context("allocating H.264 packet")?;
        // av_new_packet owns the payload and initializes the required padding.
        unsafe { ptr.as_ptr().copy_from_nonoverlapping(data.as_ptr(), len) };
        if self.vaapi {
            if restart_point(data) {
                self.history.clear();
                self.bytes = 0;
                self.replayable = true;
            }
            match self.hardware(len) {
                Ok(frame) => return Ok(frame),
                Err(err) => {
                    ensure!(self.replayable, "VAAPI: {err}");
                    eprintln!(
                        "VAAPI: {err}. Restoring {} packets in software",
                        self.history.len()
                    );
                    self.recover()?;
                }
            }
        }
        self.picture(self.packet.0)
    }
    fn picture(&self, packet: Ptr) -> Result<Frame> {
        ensure!(
            unsafe { avcodec_send_packet(self.ctx, packet) } >= 0,
            "H.264 packet rejected"
        );
        let frame = self
            .receive()?
            .context("No picture in low-delay video packet")?;
        ensure!(
            self.receive()?.is_none(),
            "Multiple pictures in one video packet"
        );
        Ok(frame)
    }
    fn hardware(&mut self, len: usize) -> Result<Frame> {
        #[cfg(test)]
        ensure!(
            !std::mem::take(&mut self.fail_next_hw),
            "injected hardware decode failure"
        );
        let frame = self.picture(self.packet.0)?;
        if self.reported != Some(frame.size) {
            self.reported = Some(frame.size);
            eprintln!("H.264 VAAPI decoded {}x{}", frame.size.0, frame.size.1);
        }
        // Keep the compressed GOP replay buffer opportunistic: never disable a
        // healthy VAAPI decoder just because a high-bitrate GOP exceeds the
        // memory cap. Free the buffer until the next IDR restart point instead.
        if self.replayable {
            if self.history.len() < MAX_GOP && self.bytes + len <= MAX_HISTORY {
                let packet = Packet(unsafe { av_packet_clone(self.packet.0) });
                ensure!(!packet.0.is_null(), "retaining compressed reference");
                self.history.push(packet);
                self.bytes += len;
            } else {
                self.history.clear();
                self.bytes = 0;
                self.replayable = false;
            }
        }
        Ok(frame)
    }
    fn recover(&mut self) -> Result<()> {
        self.vaapi = false;
        unsafe {
            avcodec_free_context(&mut self.ctx);
            self.ctx = frostlight_decoder(false);
        }
        ensure!(!self.ctx.is_null(), "Software H.264 decoder unavailable");
        for packet in std::mem::take(&mut self.history) {
            self.picture(packet.0)
                .context("Restoring H.264 reference picture")?;
        }
        self.bytes = 0;
        Ok(())
    }
    fn receive(&self) -> Result<Option<Frame>> {
        let mut f = Frame {
            raw: unsafe { av_frame_alloc() },
            drm: null_mut(),
            size: Size(0, 0),
            color: SDL_COLORSPACE_YUV_DEFAULT,
        };
        ensure!(!f.raw.is_null(), "allocating video frame");
        let result = unsafe {
            frostlight_receive(
                self.ctx,
                f.raw,
                &mut f.drm,
                &mut f.size.0,
                &mut f.size.1,
                &mut f.color,
            )
        };
        ensure!(result >= 0, "H.264 decode error {result}");
        Ok((result == 1).then_some(f))
    }
}

#[test]
fn missing_or_unrelated_video_devices_use_software() -> Result<()> {
    let root = tempfile::tempdir()?;
    let devices = root.path().join("video4linux");
    assert!(!avd_available(&devices));
    let video = devices.join("video0");
    std::fs::create_dir_all(&video)?;
    assert!(!avd_available(&devices));
    std::fs::write(video.join("name"), "USB Camera\n")?;
    assert!(!avd_available(&devices));
    std::fs::write(video.join("name"), "avd\n")?;
    assert!(avd_available(&devices));
    Ok(())
}

#[test]
fn software_replays_references_without_a_gpu() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    // Two blue 16x16 frames (libx264, zerolatency). Exercise the replay
    // boundary with a software context standing in for the first decoder.
    let idr = STANDARD.decode(
        "AAAAAQkQAAAAAWdkAAqssj2AiAAAAwAIAAADAYR4kTJAAAAAAWjrw8siwAAAAWWIhAS//ujJ/MsteeZ1GomWWg+d",
    )?;
    let predicted = STANDARD.decode("AAAAAQkwAAABQZo7EEv//uA=")?;
    let mut decoder = Decoder::open(false)?;
    decoder.vaapi = true;
    decoder.reported = Some(Size(16, 16)); // Suppress hardware diagnostics for this stand-in.
    let first = decoder.decode(&idr)?;
    assert_eq!(decoder.history.len(), 1);
    decoder.fail_next_hw = true;
    let second = decoder.decode(&predicted)?;
    assert!(!decoder.vaapi && decoder.history.is_empty());
    assert!(unsafe { frostlight_same_picture(first.raw, second.raw) });
    Ok(())
}

#[test]
fn replay_limit_drops_history_without_disabling_vaapi() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let idr = STANDARD.decode(
        "AAAAAQkQAAAAAWdkAAqssj2AiAAAAwAIAAADAYR4kTJAAAAAAWjrw8siwAAAAWWIhAS//ujJ/MsteeZ1GomWWg+d",
    )?;
    let predicted = STANDARD.decode("AAAAAQkwAAABQZo7EEv//uA=")?;
    let mut decoder = Decoder::open(false)?;
    decoder.vaapi = true;
    decoder.reported = Some(Size(16, 16));
    let first = decoder.decode(&idr)?;
    assert!(decoder.vaapi && decoder.replayable && decoder.history.len() == 1);

    // Exceeding MAX_HISTORY on a healthy VAAPI stream must free replay memory
    // and stay on VAAPI rather than forcing a software fallback.
    decoder.bytes = MAX_HISTORY;
    let second = decoder.decode(&predicted)?;
    assert!(decoder.vaapi);
    assert!(!decoder.replayable);
    assert!(decoder.history.is_empty() && decoder.bytes == 0);
    assert!(unsafe { frostlight_same_picture(first.raw, second.raw) });

    // The next IDR restart point re-arms replay history.
    let third = decoder.decode(&idr)?;
    assert!(decoder.vaapi && decoder.replayable && decoder.history.len() == 1);
    assert!(unsafe { frostlight_same_picture(first.raw, third.raw) });
    Ok(())
}

// Synthetic 16x16 Annex B IDR with a BT.709 matrix in its SPS. Exercise
// real first-frame decode without SDL initialization or a remote session.
pub fn verify() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let packet = STANDARD.decode(
        "AAAAAWdkAAqssj2AtQICAUAAAAMAQAAADKPEiZIAAAABaOvAQyyLAAABZYiEOv7mwPmWV/gbf5L/PRgSoQ==",
    )?;
    let frame = Decoder::open(false)?.decode(&packet)?;
    ensure!(
        frame.size == Size(16, 16)
            && frame.color.0 == sdl3_sys::everything::SDL_COLORSPACE_BT709_LIMITED.0,
        "FFmpeg native h264 decoder failed the BT.709 first-frame check"
    );
    Ok(())
}

#[test]
fn video_matrix() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    verify()?;
    // Same swatch without color metadata, as on older hosts.
    let packet = STANDARD.decode(
        "AAAAAWdkAAqssj2AiAAAAwAIAAADAZR4kTJAAAAAAWjrwEMsiwAAAWWIhDr+5sD5lldV43+oFD0r+OE=",
    )?;
    let frame = Decoder::open(false)?.decode(&packet)?;
    assert_eq!(frame.size, Size(16, 16));
    assert_eq!(
        frame.color.0,
        sdl3_sys::everything::SDL_COLORSPACE_BT601_LIMITED.0
    );
    Ok(())
}

#[test]
fn replay_boundaries() {
    assert!(restart_point(&[
        0, 0, 0, 1, 0x67, 2, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65
    ]));
    assert!(!restart_point(&[0, 0, 1, 0x65]));
    assert!(!restart_point(&[
        0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 1, 0x41
    ]));
    assert!(!restart_point(&[
        0, 0, 1, 0x67, 0, 0, 1, 0x68, 0, 0, 3, 1, 0x65
    ]));
}

#[test]
#[ignore = "requires an AVD device and ffmpeg with libx264"]
fn avd_equivalence() -> Result<()> {
    let mut software = Decoder::open(false)?;
    let mut auto = Decoder::new()?;
    assert!(auto.vaapi, "expected auto to open VAAPI on AVD");
    for (clip, size) in ["1280x800", "2850x1778", "1280x800"]
        .into_iter()
        .enumerate()
    {
        let params = if clip == 0 {
            "sliced-threads=0:aud=1:keyint=60:scenecut=0"
        } else {
            "sliced-threads=0:aud=1:keyint=600:scenecut=0"
        };
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size={size}:rate=60"),
                "-frames:v",
                "120",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
                "-c:v",
                "libx264",
                "-threads",
                "3",
                "-preset",
                "veryfast",
                "-profile:v",
                "high",
                "-b:v",
                "8M",
                "-tune",
                "zerolatency",
                "-x264-params",
                params,
                "-f",
                "h264",
                "-",
            ])
            .output()?;
        ensure!(output.status.success(), "synthetic FFmpeg encode failed");
        let data = output.stdout;
        let mut offsets: Vec<_> = data
            .windows(5)
            .enumerate()
            .filter_map(|(i, w)| (w == [0, 0, 0, 1, 9]).then_some(i))
            .collect();
        assert_eq!(offsets.len(), 120);
        offsets.push(data.len());
        let mut held: [Option<Frame>; 2] = [None, None];
        for (i, pair) in offsets.windows(2).enumerate() {
            let input = &data[pair[0]..pair[1]];
            if clip == 2 && i == 77 {
                assert_eq!(auto.history.len(), 77);
                auto.fail_next_hw = true; // trigger fallback partway through a reference chain
            }
            let a = software.decode(input)?;
            let b = auto.decode(input)?;
            assert_eq!(auto.vaapi, clip < 2 || i < 77);
            assert_eq!(b.has_dmabuf(), auto.vaapi);
            if clip == 0 && i == 60 {
                assert_eq!(auto.history.len(), 1);
            }
            assert_eq!(a.color.0, b.color.0);
            assert!(
                unsafe { frostlight_same_picture(a.raw, b.raw) },
                "mismatch at {size} frame {i}"
            );
            // Hold two frames across decodes and resizes like Display does,
            // ensuring VAAPI surface pools never starve.
            held[1] = held[0].replace(b);
        }
    }
    Ok(())
}
