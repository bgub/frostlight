use super::{
    codec::Frame,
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
    #[cfg(target_os = "macos")]
    fn frostlight_mac_keyboard_grab(window: *mut SDL_Window, capture: bool) -> bool;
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
                let pitch = surface.stride();
                ensure!(
                    SDL_UpdateTexture(self.texture, null(), surface.data()?.as_ptr().cast(), pitch),
                    error()
                );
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
    bar: Layer<Bar>,
    keyboard: Layer<Keyboard>,
    blocked: Layer<BlockedBanner>,
    grab_error: std::cell::Cell<Option<(std::time::Instant, &'static str)>>,
    notice: Layer<&'static str>,
    cursor: *mut SDL_Cursor,
    pub changes: u32,
    pub geometry: Option<Geometry>,
}
impl Drop for Display {
    fn drop(&mut self) {
        unsafe {
            #[cfg(target_os = "macos")]
            frostlight_mac_keyboard_grab(self.window, false);
            SDL_SetCursor(SDL_GetDefaultCursor());
            if !self.cursor.is_null() {
                SDL_DestroyCursor(self.cursor)
            }
            if !self.renderer.is_null() {
                SDL_DestroyRenderer(self.renderer)
            }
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
                let (mut w, mut h) = ((size.0 / 2).max(160), (size.1 / 2).max(100));
                let max_w = if bounds.w > 0 {
                    (bounds.w * 85 / 100).max(320)
                } else {
                    1200
                };
                let max_h = if bounds.h > 0 {
                    (bounds.h * 85 / 100).max(240)
                } else {
                    900
                };
                if w > max_w || h > max_h {
                    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
                    w = ((w as f64 * scale).round() as i32).max(160);
                    h = ((h as f64 * scale).round() as i32).max(100);
                }
                Size(w, h)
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
                bar: Layer::new(),
                keyboard: Layer::new(),
                blocked: Layer::new(),
                notice: Layer::new(),
                grab_error: Default::default(),
                cursor: null_mut(),
                changes: 0,
                geometry,
            };
            ensure!(!d.renderer.is_null(), error());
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
    pub fn resize(&mut self, size: Size) -> Result<()> {
        unsafe {
            let Size(w, h) = size;
            let props = SDL_CreateProperties();
            ensure!(props.0 != 0, error());
            let configured = [
                (
                    SDL_PROP_TEXTURE_CREATE_FORMAT_NUMBER,
                    SDL_PIXELFORMAT_IYUV.0 as i64,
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
            if !self.texture.is_null() {
                SDL_DestroyTexture(self.texture)
            }
            self.texture = texture;
            self.size = size;
            ensure!(
                SDL_SetRenderLogicalPresentation(
                    self.renderer,
                    w,
                    h,
                    SDL_LOGICAL_PRESENTATION_LETTERBOX
                ),
                error()
            );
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
        if self.size != f.size || self.color != f.color {
            self.color = f.color;
            self.resize(f.size)?;
        }
        ensure!(unsafe { f.upload(self.texture) }, error());
        Ok(())
    }
    pub fn full(&self) -> bool {
        unsafe { SDL_GetWindowFlags(self.window).0 & SDL_WINDOW_FULLSCREEN.0 != 0 }
    }
    pub fn keyboard_grab(&self, capture: bool) {
        let sdl_ok = unsafe { SDL_SetWindowKeyboardGrab(self.window, capture) };
        #[cfg(target_os = "macos")]
        let ok = unsafe { frostlight_mac_keyboard_grab(self.window, capture) } && sdl_ok;
        #[cfg(not(target_os = "macos"))]
        let ok = sdl_ok;
        if ok {
            self.grab_error.set(None);
        } else {
            if !sdl_ok {
                eprintln!("Could not change shortcut capture: {}", error());
            }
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
        let r = self.renderer;
        let Size(w, h) = self.window_size();
        if w <= 0 || h <= 0 {
            return Ok(());
        }
        let width = (308. * self.size.0 as f32 / w as f32).min(self.size.0 as f32);
        let height = width * 84. / 308.;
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
                    self.notice.draw(
                        r,
                        message,
                        overlay::reconnecting,
                        dst(Rect((w as f64 - 308.) / 2., 8., 308., 84.)),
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
                ensure!(
                    SDL_SetRenderLogicalPresentation(
                        r,
                        self.size.0,
                        self.size.1,
                        SDL_LOGICAL_PRESENTATION_LETTERBOX
                    ),
                    error()
                );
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
