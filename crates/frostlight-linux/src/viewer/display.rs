use super::{
    codec::{Dmabuf, Frame},
    geometry::Geometry,
    keys::{Keyboard, Rect},
    overlay::{self, Bar, BlockedBanner},
    stream::Shape,
};
use crate::protocol::Size;

use anyhow::{Result, ensure};
use sdl3_sys::everything::*;
use std::{
    ffi::CStr,
    ptr::{null, null_mut},
};
unsafe extern "C" {
    fn frostlight_window_icon(window: *mut SDL_Window, png: *const u8, len: usize);
}

pub(super) unsafe fn renderer(window: *mut SDL_Window) -> *mut SDL_Renderer {
    unsafe {
        let preferred = SDL_CreateRenderer(window, null());
        if !preferred.is_null() {
            return preferred;
        }
        eprintln!("SDL renderer unavailable: {}. Trying software", error());
        SDL_CreateRenderer(window, c"software".as_ptr())
    }
}

pub fn error() -> anyhow::Error {
    anyhow::anyhow!(
        "{}",
        unsafe { CStr::from_ptr(SDL_GetError()) }.to_string_lossy()
    )
}
pub fn wake() {
    unsafe {
        let mut e: SDL_Event = std::mem::zeroed();
        e.r#type = SDL_EVENT_USER.0;
        SDL_PushEvent(&mut e);
    }
}
pub struct Sdl;
impl Sdl {
    pub fn app_id(id: &str) {
        if let Ok(id) = std::ffi::CString::new(id) {
            unsafe {
                SDL_SetHint(SDL_HINT_APP_ID, id.as_ptr());
            }
        }
    }

    pub fn init(bench: bool) -> Result<Self> {
        unsafe {
            // Some SDL builds prefer Xwayland even when a Wayland socket is
            // advertised. Respect user driver lists and offscreen test hints.
            if ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
                .iter()
                .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
                && std::env::var_os("SDL_VIDEODRIVER").is_none()
            {
                SDL_SetHintWithPriority(
                    SDL_HINT_VIDEO_DRIVER,
                    c"wayland,x11".as_ptr(),
                    SDL_HINT_DEFAULT,
                );
            }
            if bench {
                SDL_SetHint(SDL_HINT_APP_ID, c"frostlight-benchmark".as_ptr());
            }
            SDL_SetHint(SDL_HINT_MOUSE_DPI_SCALE_CURSORS, c"1".as_ptr());
            ensure!(SDL_Init(SDL_INIT_VIDEO), error());
        }
        Ok(Self)
    }
    pub fn primary(&self) -> Result<Size> {
        unsafe {
            let mode = SDL_GetCurrentDisplayMode(SDL_GetPrimaryDisplay())
                .as_ref()
                .ok_or_else(error)?;
            let pixels = |n: i32| (n as f32 * mode.pixel_density).round() as i32 & !1;
            Ok(Size(pixels(mode.w), pixels(mode.h)))
        }
    }
}
impl Drop for Sdl {
    fn drop(&mut self) {
        unsafe { SDL_Quit() }
    }
}

// Textures are children of the renderer. Each overlay holds just its most
// recent rasterization and reuses its GPU allocation when state changes.
struct Layer<T> {
    state: Option<T>,
    texture: *mut SDL_Texture,
}
pub(super) unsafe fn upload_surface(
    texture: *mut SDL_Texture,
    surface: &mut cairo::ImageSurface,
) -> Result<()> {
    let pitch = surface.stride();
    ensure!(
        unsafe { SDL_UpdateTexture(texture, null(), surface.data()?.as_ptr().cast(), pitch) },
        error()
    );
    Ok(())
}

unsafe fn set_letterbox(r: *mut SDL_Renderer, Size(w, h): Size) -> Result<()> {
    ensure!(
        unsafe {
            SDL_SetRenderLogicalPresentation(r, w, h, SDL_LOGICAL_PRESENTATION_LETTERBOX)
        },
        error()
    );
    Ok(())
}

impl<T: Copy + Eq> Layer<T> {
    fn new() -> Self {
        Self {
            state: None,
            texture: null_mut(),
        }
    }
    fn draw(
        &mut self,
        renderer: *mut SDL_Renderer,
        state: T,
        paint: fn(T) -> Result<cairo::ImageSurface>,
        dest: SDL_FRect,
    ) -> Result<()> {
        unsafe {
            if self.state != Some(state) {
                let mut surface = paint(state)?;
                if self.texture.is_null() {
                    self.texture = SDL_CreateTexture(
                        renderer,
                        SDL_PIXELFORMAT_ARGB8888,
                        SDL_TEXTUREACCESS_STATIC,
                        surface.width(),
                        surface.height(),
                    );
                    ensure!(
                        !self.texture.is_null()
                            && SDL_SetTextureBlendMode(
                                self.texture,
                                SDL_BLENDMODE_BLEND_PREMULTIPLIED
                            ),
                        error()
                    );
                }
                upload_surface(self.texture, &mut surface)?;
                self.state = Some(state);
            }
            ensure!(
                SDL_RenderTexture(renderer, self.texture, null(), &dest),
                error()
            );
        }
        Ok(())
    }
}
pub struct Display {
    window: *mut SDL_Window,
    renderer: *mut SDL_Renderer,
    texture: *mut SDL_Texture,
    pub size: Size,
    color: SDL_Colorspace,
    format: SDL_PixelFormat,
    dmabuf: Option<Dmabuf>,
    zerocopy_logged: bool,
    current_frame: Option<Frame>,
    retiring_frame: Option<Frame>,
    bar: Layer<Bar>,
    keyboard: Layer<Keyboard>,
    blocked: Layer<BlockedBanner>,
    grab_error: std::cell::Cell<Option<(std::time::Instant, &'static str)>>,
    // This window's shortcut capture choice; reconnects reuse the Display.
    pub capture_choice: std::cell::Cell<Option<bool>>,
    grabbed: std::cell::Cell<bool>,
    #[cfg(test)]
    pub reject_grab: std::cell::Cell<bool>,
    notice: Layer<&'static str>,
    cursor: *mut SDL_Cursor,
    pub changes: u32,
    pub geometry: Option<Geometry>,
}
impl Drop for Display {
    fn drop(&mut self) {
        unsafe {
            SDL_SetCursor(SDL_GetDefaultCursor());
            if !self.cursor.is_null() {
                SDL_DestroyCursor(self.cursor)
            }
            if !self.renderer.is_null() {
                SDL_DestroyRenderer(self.renderer)
            }
            // Release held VAAPI/DMA-BUF frames and EGL helper state only after
            // the renderer (and its GL textures/context) has been torn down.
            self.current_frame = None;
            self.retiring_frame = None;
            self.dmabuf = None;
            SDL_DestroyWindow(self.window)
        }
    }
}
impl Display {
    pub fn new(
        size: Size,
        control: bool,
        windowed: bool,
        bench: bool,
        floating: bool,
        geometry: Option<Geometry>,
    ) -> Result<Self> {
        let mut flags = SDL_WINDOW_HIGH_PIXEL_DENSITY | SDL_WINDOW_RESIZABLE;
        if bench {
            flags |= SDL_WINDOW_NOT_FOCUSABLE;
        } else if !windowed {
            flags |= SDL_WINDOW_FULLSCREEN;
        }
        let title = if control {
            c"frostlight"
        } else {
            c"frostlight  ·  View only"
        };
        unsafe {
            let mut bounds = SDL_Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            };
            SDL_GetDisplayUsableBounds(SDL_GetPrimaryDisplay(), &mut bounds);
            let default = if floating {
                let raw = Size((size.0 / 2).max(160), (size.1 / 2).max(100));
                let max = Size(
                    if bounds.w > 0 { (bounds.w * 85 / 100).max(320) } else { 1200 },
                    if bounds.h > 0 { (bounds.h * 85 / 100).max(240) } else { 900 },
                );
                let fitted = super::geometry::fit_within(raw, max);
                Size(fitted.0.max(160), fitted.1.max(100))
            } else {
                let w = 1200.min(1000 * size.0 / size.1).max(160);
                Size(w, (w * size.1 / size.0).clamp(100, 1200))
            };
            let initial = geometry
                .as_ref()
                .map_or(default, |g| g.initial(default, Size(bounds.w, bounds.h)));
            let window = SDL_CreateWindow(title.as_ptr(), initial.0, initial.1, flags);
            ensure!(!window.is_null(), error());
            let mut d = Self {
                window,
                renderer: renderer(window),
                texture: null_mut(),
                size,
                color: SDL_COLORSPACE_YUV_DEFAULT,
                format: SDL_PIXELFORMAT_IYUV,
                dmabuf: None,
                zerocopy_logged: false,
                current_frame: None,
                retiring_frame: None,
                bar: Layer::new(),
                keyboard: Layer::new(),
                blocked: Layer::new(),
                notice: Layer::new(),
                grab_error: Default::default(),
                capture_choice: Default::default(),
                grabbed: Default::default(),
                #[cfg(test)]
                reject_grab: Default::default(),
                cursor: null_mut(),
                changes: 0,
                geometry,
            };
            ensure!(!d.renderer.is_null(), error());
            d.dmabuf = Dmabuf::new(d.renderer);
            eprintln!(
                "{}x{} via {} / {}",
                size.0,
                size.1,
                CStr::from_ptr(SDL_GetCurrentVideoDriver()).to_string_lossy(),
                CStr::from_ptr(SDL_GetRendererName(d.renderer)).to_string_lossy()
            );
            d.resize(size)?;
            if control {
                SDL_ShowCursor();
            }
            Ok(d)
        }
    }
    pub fn title(&self, label: &str, host: &str, allowed: bool) -> Result<()> {
        let suffix = if allowed { "" } else { " · View only" };
        let text = std::ffi::CString::new(format!("{label}  ·  {host}{suffix}"))?;
        ensure!(
            unsafe { SDL_SetWindowTitle(self.window, text.as_ptr()) },
            error()
        );
        Ok(())
    }
    pub fn icon(&self, png: &[u8]) {
        unsafe { frostlight_window_icon(self.window, png.as_ptr(), png.len()) }
    }
    pub fn release_frames(&mut self) {
        if !self.renderer.is_null() {
            unsafe {
                SDL_FlushRenderer(self.renderer);
            }
        }
        self.current_frame = None;
        self.retiring_frame = None;
    }
    pub fn resize(&mut self, size: Size) -> Result<()> {
        unsafe {
            let Size(w, h) = size;
            let props = SDL_CreateProperties();
            ensure!(props.0 != 0, error());
            let configured = [
                (
                    SDL_PROP_TEXTURE_CREATE_FORMAT_NUMBER,
                    self.format.0 as i64,
                ),
                (
                    SDL_PROP_TEXTURE_CREATE_ACCESS_NUMBER,
                    SDL_TEXTUREACCESS_STREAMING.0 as i64,
                ),
                (SDL_PROP_TEXTURE_CREATE_WIDTH_NUMBER, w as i64),
                (SDL_PROP_TEXTURE_CREATE_HEIGHT_NUMBER, h as i64),
                (
                    SDL_PROP_TEXTURE_CREATE_COLORSPACE_NUMBER,
                    self.color.0 as i64,
                ),
            ]
            .into_iter()
            .all(|(key, value)| SDL_SetNumberProperty(props, key, value));
            let texture = if configured {
                SDL_CreateTextureWithProperties(self.renderer, props)
            } else {
                null_mut()
            };
            SDL_DestroyProperties(props);
            ensure!(!texture.is_null(), error());
            self.release_frames();
            if !self.texture.is_null() {
                SDL_DestroyTexture(self.texture)
            }
            self.texture = texture;
            self.size = size;
            set_letterbox(self.renderer, size)?;
        }
        Ok(())
    }
    pub fn upload(&mut self, f: Frame, follow: bool) -> Result<()> {
        if self.size != f.size {
            ensure!(
                follow
                    && [f.size.0, f.size.1]
                        .iter()
                        .all(|n| (2..=crate::protocol::LIMIT).contains(n) && n % 2 == 0),
                "Unexpected video dimensions {:?}",
                f.size
            );
            eprintln!("Stream resized to {}x{}", f.size.0, f.size.1);
        }
        let format = f.pixel_format();
        if self.size != f.size || self.color != f.color || self.format != format {
            self.color = f.color;
            self.format = format;
            self.resize(f.size)?;
        }
        if f.has_dmabuf()
            && let Some(dmabuf) = self.dmabuf.as_ref()
        {
            if unsafe { f.import_dmabuf(dmabuf, self.renderer, self.texture) } {
                if !self.zerocopy_logged {
                    self.zerocopy_logged = true;
                    eprintln!("Video path: zero-copy DMA-BUF (EGLImage)");
                }
                self.retiring_frame = self.current_frame.replace(f);
                return Ok(());
            }
            eprintln!("Zero-copy DMA-BUF import unavailable, falling back to NV12 upload");
            self.dmabuf = None;
            // Recreate the NV12 texture so GL storage and swizzle state are clean for CPU upload.
            self.resize(f.size)?;
        }
        self.release_frames();
        ensure!(unsafe { f.upload(self.texture) }, error());
        Ok(())
    }
    pub fn full(&self) -> bool {
        unsafe { SDL_GetWindowFlags(self.window).0 & SDL_WINDOW_FULLSCREEN.0 != 0 }
    }
    pub fn grabbed(&self) -> bool {
        self.grabbed.get()
    }
    pub fn keyboard_grab(&self, capture: bool) {
        #[cfg(test)]
        let rejected = self.reject_grab.get();
        #[cfg(not(test))]
        let rejected = false;
        if !rejected && unsafe { SDL_SetWindowKeyboardGrab(self.window, capture) } {
            self.grabbed.set(capture);
            self.grab_error.set(None);
        } else {
            eprintln!("Could not change shortcut capture: {}", error());
            let message = if capture {
                "Some shortcuts stay local"
            } else {
                "Could not release shortcuts"
            };
            self.grab_error
                .set(Some((std::time::Instant::now(), message)));
        }
    }
    pub fn expire_grab_notice(&self) -> bool {
        if self
            .grab_error
            .get()
            .is_some_and(|(start, _)| start.elapsed().as_secs() >= 5)
        {
            self.grab_error.set(None);
            return true;
        }
        false
    }
    pub fn toggle(&self) -> Result<()> {
        let full = !self.full();
        unsafe {
            ensure!(SDL_SetWindowFullscreen(self.window, full), error());
        }
        Ok(())
    }
    pub fn remember_size(&mut self) {
        let excluded =
            SDL_WINDOW_FULLSCREEN | SDL_WINDOW_MAXIMIZED | SDL_WINDOW_MINIMIZED | SDL_WINDOW_HIDDEN;
        if self.geometry.is_none() || unsafe { SDL_GetWindowFlags(self.window).0 & excluded.0 != 0 }
        {
            return;
        }
        let size = self.window_size();
        if let Some(g) = &mut self.geometry {
            let _ = g.remember(size);
        }
    }
    pub fn window_size(&self) -> Size {
        let mut s = Size(0, 0);
        unsafe {
            SDL_GetWindowSize(self.window, &mut s.0, &mut s.1);
        }
        s
    }
    pub fn pixels(&self) -> Size {
        let mut s = Size(0, 0);
        unsafe {
            SDL_GetWindowSizeInPixels(self.window, &mut s.0, &mut s.1);
        }
        s
    }
    pub fn pointer(&self, x: f32, y: f32, drag: bool) -> Option<(i32, i32)> {
        let (mut a, mut b) = (0., 0.);
        if !unsafe { SDL_RenderCoordinatesFromWindow(self.renderer, x, y, &mut a, &mut b) } {
            return None;
        }
        let (x, y) = (a / self.size.0 as f32, b / self.size.1 as f32);
        if !drag && (!(0.0..1.).contains(&x) || !(0.0..1.).contains(&y)) {
            return None;
        }
        let norm = |v: f32| (v.clamp(0., 1.) * 65535.) as i32;
        Some((norm(x), norm(y)))
    }
    pub fn reconnecting(&mut self, notice: &'static str) -> Result<()> {
        self.release_frames();
        let r = self.renderer;
        let Size(w, h) = self.window_size();
        if w <= 0 || h <= 0 {
            return Ok(());
        }
        let (nw, nh) = (overlay::NOTICE_SIZE.0 as f32, overlay::NOTICE_SIZE.1 as f32);
        let width = (nw * self.size.0 as f32 / w as f32).min(self.size.0 as f32);
        let height = width * nh / nw;
        let dst = SDL_FRect {
            x: (self.size.0 as f32 - width) / 2.,
            y: (self.size.1 as f32 - height) / 2.,
            w: width,
            h: height,
        };
        unsafe {
            SDL_SetCursor(SDL_GetDefaultCursor());
            ensure!(SDL_RenderClear(r), error());
            self.notice.draw(r, notice, overlay::reconnecting, dst)?;
            ensure!(SDL_RenderPresent(r), error());
        }
        Ok(())
    }
    pub fn present(&mut self, ui: Option<(Bar, Keyboard, Option<BlockedBanner>)>) -> Result<()> {
        let r = self.renderer;
        unsafe {
            ensure!(
                SDL_RenderClear(r) && SDL_RenderTexture(r, self.texture, null(), null()),
                error()
            );
            if let Some((bar, k, banner)) = ui {
                let Size(w, h) = self.window_size();
                if w <= 0 || h <= 0 {
                    return Ok(());
                }
                let (mut pw, mut ph) = (0, 0);
                ensure!(
                    SDL_GetRenderOutputSize(r, &mut pw, &mut ph)
                        && SDL_SetRenderLogicalPresentation(
                            r,
                            0,
                            0,
                            SDL_LOGICAL_PRESENTATION_DISABLED
                        ),
                    error()
                );
                let (sx, sy) = (pw as f64 / w as f64, ph as f64 / h as f64);
                let dst = |Rect(x, y, w, h): Rect| SDL_FRect {
                    x: (x * sx) as f32,
                    y: (y * sy) as f32,
                    w: (w * sx) as f32,
                    h: (h * sy) as f32,
                };
                if let Some((_, message)) = self.grab_error.get() {
                    let (nw, nh) = (overlay::NOTICE_SIZE.0 as f64, overlay::NOTICE_SIZE.1 as f64);
                    self.notice.draw(
                        r,
                        message,
                        overlay::reconnecting,
                        dst(Rect((w as f64 - nw) / 2., 8., nw, nh)),
                    )?;
                } else if let Some(banner) = banner {
                    self.blocked.draw(
                        r,
                        banner,
                        overlay::blocked,
                        dst(BlockedBanner::bounds(Size(w, h))),
                    )?;
                }
                if k.open {
                    self.keyboard
                        .draw(r, k, overlay::keyboard, dst(k.bounds(Size(w, h))))?;
                }
                self.bar
                    .draw(r, bar, overlay::toolbar, dst(Bar::bounds(Size(w, h))))?;
                set_letterbox(r, self.size)?;
            }
            ensure!(SDL_RenderPresent(r), error());
        }
        Ok(())
    }
    pub fn update_cursor(&mut self, shape: Option<Shape>, local: bool, percent: u32) {
        let mut old = null_mut();
        if let Some(mut source) = shape {
            old = self.cursor;
            self.cursor = make_cursor(&mut source, percent);
            if !self.cursor.is_null() {
                self.changes += 1;
            }
        }
        unsafe {
            let wanted = if local || self.cursor.is_null() {
                SDL_GetDefaultCursor()
            } else {
                self.cursor
            };
            if !wanted.is_null() && SDL_GetCursor() != wanted {
                SDL_SetCursor(wanted);
            }
            if !old.is_null() && old != self.cursor {
                SDL_DestroyCursor(old)
            }
        }
    }
}
fn make_cursor(shape: &mut Shape, percent: u32) -> *mut SDL_Cursor {
    let (Size(w, h), x, y) = shape.scaled(percent);
    let Size(sw, sh) = shape.size;
    unsafe {
        let src = SDL_CreateSurfaceFrom(
            2 * sw,
            2 * sh,
            SDL_PIXELFORMAT_RGBA32,
            shape.rgba.as_mut_ptr().cast(),
            sw * 8,
        );
        if src.is_null() {
            return null_mut();
        }
        let lo = SDL_ScaleSurface(src, w, h, SDL_SCALEMODE_LINEAR);
        let hi = SDL_ScaleSurface(src, 2 * w, 2 * h, SDL_SCALEMODE_LINEAR);
        SDL_DestroySurface(src);
        if !hi.is_null() {
            if !lo.is_null() {
                SDL_AddSurfaceAlternateImage(lo, hi);
            }
            SDL_DestroySurface(hi);
        }
        if lo.is_null() {
            return null_mut();
        }
        let cursor = SDL_CreateColorCursor(lo, x, y);
        SDL_DestroySurface(lo);
        cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::codec::Decoder;

    fn open_fds() -> usize {
        std::fs::read_dir("/proc/self/fd")
            .map(|d| d.count())
            .unwrap_or(0)
    }

    fn encode_clip(size: &str, frames: usize, colorspace: Option<&str>) -> Result<Vec<Vec<u8>>> {
        let mut cmd = std::process::Command::new("ffmpeg");
        cmd.args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            &format!("testsrc2=size={size}:rate=60"),
            "-frames:v",
            &frames.to_string(),
            "-pix_fmt",
            "yuv420p",
        ]);
        if let Some(cs) = colorspace {
            cmd.args(["-colorspace", cs]);
        }
        let output = cmd
            .args([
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
                "sliced-threads=0:aud=1:keyint=60:scenecut=0",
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
        ensure!(offsets.len() == frames, "unexpected AU count");
        offsets.push(data.len());
        Ok(offsets.windows(2).map(|p| data[p[0]..p[1]].to_vec()).collect())
    }

    unsafe fn make_video_texture(
        renderer: *mut SDL_Renderer,
        format: SDL_PixelFormat,
        size: Size,
        color: SDL_Colorspace,
    ) -> Result<*mut SDL_Texture> {
        unsafe {
            let props = SDL_CreateProperties();
            ensure!(props.0 != 0, error());
            let ok = [
                (SDL_PROP_TEXTURE_CREATE_FORMAT_NUMBER, format.0 as i64),
                (
                    SDL_PROP_TEXTURE_CREATE_ACCESS_NUMBER,
                    SDL_TEXTUREACCESS_STREAMING.0 as i64,
                ),
                (SDL_PROP_TEXTURE_CREATE_WIDTH_NUMBER, size.0 as i64),
                (SDL_PROP_TEXTURE_CREATE_HEIGHT_NUMBER, size.1 as i64),
                (SDL_PROP_TEXTURE_CREATE_COLORSPACE_NUMBER, color.0 as i64),
            ]
            .into_iter()
            .all(|(k, v)| SDL_SetNumberProperty(props, k, v));
            let tex = if ok {
                SDL_CreateTextureWithProperties(renderer, props)
            } else {
                null_mut()
            };
            SDL_DestroyProperties(props);
            ensure!(!tex.is_null(), error());
            Ok(tex)
        }
    }

    unsafe fn render_and_compare(
        renderer: *mut SDL_Renderer,
        tex_a: *mut SDL_Texture,
        tex_b: *mut SDL_Texture,
        overlay: *mut SDL_Texture,
        size: Size,
    ) -> Result<()> {
        unsafe {
            let rt_a = SDL_CreateTexture(
                renderer,
                SDL_PIXELFORMAT_ABGR8888,
                SDL_TEXTUREACCESS_TARGET,
                size.0,
                size.1,
            );
            let rt_b = SDL_CreateTexture(
                renderer,
                SDL_PIXELFORMAT_ABGR8888,
                SDL_TEXTUREACCESS_TARGET,
                size.0,
                size.1,
            );
            ensure!(!rt_a.is_null() && !rt_b.is_null(), error());
            let ov_dst = SDL_FRect {
                x: 16.,
                y: 16.,
                w: 64.,
                h: 64.,
            };

            ensure!(
                SDL_SetRenderTarget(renderer, rt_a)
                    && SDL_RenderClear(renderer)
                    && SDL_RenderTexture(renderer, tex_a, null(), null())
                    && SDL_RenderTexture(renderer, overlay, null(), &ov_dst),
                error()
            );
            let surf_a = SDL_RenderReadPixels(renderer, null());
            ensure!(!surf_a.is_null(), error());

            ensure!(
                SDL_SetRenderTarget(renderer, rt_b)
                    && SDL_RenderClear(renderer)
                    && SDL_RenderTexture(renderer, tex_b, null(), null())
                    && SDL_RenderTexture(renderer, overlay, null(), &ov_dst),
                error()
            );
            let surf_b = SDL_RenderReadPixels(renderer, null());
            ensure!(!surf_b.is_null(), error());
            ensure!(SDL_SetRenderTarget(renderer, null_mut()), error());

            let row_bytes = (size.0 as usize) * 4;
            let pa = (*surf_a).pixels as *const u8;
            let pb = (*surf_b).pixels as *const u8;
            let pitch_a = (*surf_a).pitch as usize;
            let pitch_b = (*surf_b).pitch as usize;
            let mut diff_rows = 0usize;
            for y in 0..size.1 as usize {
                let ra = std::slice::from_raw_parts(pa.add(y * pitch_a), row_bytes);
                let rb = std::slice::from_raw_parts(pb.add(y * pitch_b), row_bytes);
                if ra != rb {
                    diff_rows += 1;
                }
            }
            SDL_DestroySurface(surf_a);
            SDL_DestroySurface(surf_b);
            SDL_DestroyTexture(rt_a);
            SDL_DestroyTexture(rt_b);
            ensure!(
                diff_rows == 0,
                "rendered pixels differed on {diff_rows} rows at {}x{}",
                size.0,
                size.1
            );
            Ok(())
        }
    }

    #[test]
    #[ignore = "requires an AVD device, EGL/Wayland, and ffmpeg with libx264"]
    fn avd_zerocopy_render_equivalence() -> Result<()> {
        let _sdl = Sdl::init(false)?;
        let clips = [
            ("1280x800", Some("bt709"), 10),
            ("2850x1778", Some("bt709"), 10),
            ("2850x1778", None, 4),
            ("1280x800", Some("bt709"), 10),
        ];
        let encoded: Vec<_> = clips
            .iter()
            .map(|(size, cs, n)| encode_clip(size, *n, *cs))
            .collect::<Result<_>>()?;

        let fds_before = open_fds();
        unsafe {
            let win = SDL_CreateWindow(c"zc-test".as_ptr(), 320, 200, SDL_WINDOW_HIDDEN);
            ensure!(!win.is_null(), error());
            let ren = SDL_CreateRenderer(win, null());
            ensure!(!ren.is_null(), error());
            let rname = CStr::from_ptr(SDL_GetRendererName(ren)).to_string_lossy();
            let dmabuf = Dmabuf::new(ren)
                .ok_or_else(|| anyhow::anyhow!("Dmabuf::new failed on {rname}"))?;
            let overlay = SDL_CreateTexture(
                ren,
                SDL_PIXELFORMAT_ARGB8888,
                SDL_TEXTUREACCESS_STATIC,
                64,
                64,
            );
            ensure!(
                !overlay.is_null()
                    && SDL_SetTextureBlendMode(overlay, SDL_BLENDMODE_BLEND_PREMULTIPLIED),
                error()
            );
            let pixels = vec![0x8020_4060u32; 64 * 64];
            ensure!(
                SDL_UpdateTexture(overlay, null(), pixels.as_ptr().cast(), 64 * 4),
                error()
            );

            let mut hw = Decoder::new()?;
            let mut sw = Decoder::open(false)?;
            let mut held: [Option<Frame>; 2] = [None, None];
            for packets in &encoded {
                for (i, pkt) in packets.iter().enumerate() {
                    let f_hw = hw.decode(pkt)?;
                    let f_sw = sw.decode(pkt)?;
                    ensure!(f_hw.has_dmabuf(), "expected DMA-BUF from AVD");
                    ensure!(f_hw.size == f_sw.size && f_hw.color == f_sw.color);
                    let nv12_zc =
                        make_video_texture(ren, SDL_PIXELFORMAT_NV12, f_hw.size, f_hw.color)?;
                    let iyuv_sw =
                        make_video_texture(ren, SDL_PIXELFORMAT_IYUV, f_sw.size, f_sw.color)?;
                    ensure!(
                        f_hw.import_dmabuf(&dmabuf, ren, nv12_zc),
                        "DMA-BUF EGLImage import failed on {rname}"
                    );
                    ensure!(f_sw.upload(iyuv_sw), error());
                    if i == 0 || i + 1 == packets.len() {
                        render_and_compare(ren, nv12_zc, iyuv_sw, overlay, f_hw.size)?;
                        // Also verify direct NV12 CPU upload fallback matches bit-for-bit.
                        let nv12_cpu = make_video_texture(
                            ren,
                            SDL_PIXELFORMAT_NV12,
                            f_hw.size,
                            f_hw.color,
                        )?;
                        ensure!(f_hw.upload(nv12_cpu), error());
                        render_and_compare(ren, nv12_cpu, iyuv_sw, overlay, f_hw.size)?;
                        SDL_DestroyTexture(nv12_cpu);
                    }
                    held[1] = held[0].replace(f_hw);
                    SDL_DestroyTexture(nv12_zc);
                    SDL_DestroyTexture(iyuv_sw);
                }
            }
            SDL_FlushRenderer(ren);
            drop(held);
            SDL_DestroyTexture(overlay);
            SDL_DestroyRenderer(ren);
            drop(dmabuf);
            SDL_DestroyWindow(win);
        }
        let fds_after = open_fds();
        ensure!(
            fds_after <= fds_before + 2,
            "possible FD leak: before={fds_before} after={fds_after}"
        );
        Ok(())
    }
}
