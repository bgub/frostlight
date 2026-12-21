use super::{
    apps::Window,
    display::{Sdl, error},
    keys::Rect,
    overlay::{canvas, rounded},
};
use anyhow::{Result, ensure};
use cairo::{Context, FontSlant, FontWeight, ImageSurface};
use sdl3_sys::everything::*;
use std::{
    ffi::CStr,
    ptr::{null, null_mut},
};
const W: i32 = 580;
const TOP: i32 = 82;
const ROW: i32 = 58;
const VISIBLE: usize = 7;

fn matches(windows: &[Window], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    windows
        .iter()
        .enumerate()
        .filter(|(_, w)| {
            let text = w.label().to_lowercase();
            q.split_whitespace().all(|word| text.contains(word))
        })
        .map(|(i, _)| i)
        .collect()
}

fn label(c: &Context, x: f64, y: f64, size: f64, text: &str, bold: bool) -> Result<()> {
    c.select_font_face(
        "sans",
        FontSlant::Normal,
        if bold {
            FontWeight::Bold
        } else {
            FontWeight::Normal
        },
    );
    c.set_font_size(size);
    c.move_to(x, y);
    c.show_text(text)?;
    Ok(())
}

#[derive(Default)]
struct Selection {
    query: String,
    selected: usize,
    offset: usize,
}
impl Selection {
    fn move_to(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
        self.offset = self
            .offset
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(VISIBLE));
    }
    fn draw(
        &self,
        host: &str,
        windows: &[Window],
        results: &[usize],
        height: i32,
    ) -> Result<ImageSurface> {
        let (surface, c) = canvas(W, height)?;
        c.set_source_rgb(0.075, 0.084, 0.106);
        c.paint()?;
        c.set_source_rgb(0.58, 0.79, 0.99);
        c.save()?;
        c.rectangle(22., 0., 450., 32.);
        c.clip();
        label(&c, 22., 24., 12., &format!("frostlight   /   {host}"), true)?;
        c.restore()?;
        c.set_source_rgb(0.66, 0.7, 0.77);
        label(
            &c,
            488.,
            24.,
            12.,
            &format!(
                "{} of {}",
                if results.is_empty() {
                    0
                } else {
                    self.selected + 1
                },
                results.len()
            ),
            false,
        )?;
        c.new_path();
        c.arc(30., 52., 7., 0., std::f64::consts::TAU);
        c.move_to(35., 57.);
        c.line_to(41., 63.);
        c.stroke()?;
        if self.query.is_empty() {
            label(&c, 54., 60., 18., "Search open windows", false)?;
        } else {
            c.set_source_rgb(0.96, 0.97, 1.);
            label(&c, 54., 60., 18., &self.query, false)?;
        }
        c.set_source_rgba(1., 1., 1., 0.1);
        c.rectangle(0., 74., W as f64, 1.);
        c.fill()?;
        if results.is_empty() {
            c.set_source_rgb(0.75, 0.78, 0.84);
            label(&c, 24., 117., 15., "No matching windows", false)?;
        }
        for (row, &index) in results.iter().skip(self.offset).take(VISIBLE).enumerate() {
            let item = &windows[index];
            let y = TOP as f64 + row as f64 * ROW as f64;
            let active = self.offset + row == self.selected;
            if active {
                rounded(&c, Rect(10., y, 560., 54.), 10.);
                c.set_source_rgb(0.155, 0.245, 0.37);
                c.fill()?;
            }
            c.save()?;
            c.rectangle(22., y, 486., 54.);
            c.clip();
            c.set_source_rgb(0.97, 0.98, 1.);
            label(&c, 24., y + 22., 15., &item.app, true)?;
            c.set_source_rgb(0.73, 0.78, 0.86);
            label(&c, 24., y + 42., 13., &item.title, false)?;
            c.restore()?;
            if active {
                c.set_source_rgb(0.61, 0.83, 1.);
                label(&c, 515., y + 32., 13., "Open", true)?;
            }
        }
        c.set_source_rgb(0.64, 0.69, 0.77);
        label(
            &c,
            22.,
            height as f64 - 14.,
            12.,
            "↑ ↓   Navigate      Enter   Open      Esc   Cancel",
            false,
        )?;
        Ok(surface)
    }
}

struct Picker {
    win: *mut SDL_Window,
    renderer: *mut SDL_Renderer,
    texture: *mut SDL_Texture,
}
impl Drop for Picker {
    fn drop(&mut self) {
        unsafe {
            if !self.renderer.is_null() {
                SDL_DestroyRenderer(self.renderer);
            }
            SDL_DestroyWindow(self.win);
            SDL_ResetHint(SDL_HINT_APP_ID);
        }
    }
}
pub(super) fn choose(host: &str, windows: &[Window]) -> Result<Option<usize>> {
    let _sdl = Sdl::init(false)?;
    let height = TOP + ROW * windows.len().clamp(1, VISIBLE) as i32 + 38;
    unsafe {
        SDL_SetHint(SDL_HINT_APP_ID, c"frostlight-picker".as_ptr());
        let win = SDL_CreateWindow(
            c"frostlight · Mac windows".as_ptr(),
            W,
            height,
            SDL_WINDOW_HIGH_PIXEL_DENSITY,
        );
        ensure!(!win.is_null(), error());
        let r = super::display::renderer(win);
        let mut picker = Picker {
            win,
            renderer: r,
            texture: null_mut(),
        };
        ensure!(!r.is_null(), error());
        picker.texture = SDL_CreateTexture(
            r,
            SDL_PIXELFORMAT_ARGB8888,
            SDL_TEXTUREACCESS_STREAMING,
            W * 2,
            height * 2,
        );
        ensure!(
            !picker.texture.is_null() && SDL_StartTextInput(win),
            error()
        );
        ensure!(
            SDL_SetRenderLogicalPresentation(r, W, height, SDL_LOGICAL_PRESENTATION_LETTERBOX),
            error()
        );
        let mut state = Selection::default();
        let mut results = matches(windows, "");
        let mut redraw = true;
        // Hyprland can clip the initial presents to the opening animation.
        // Present the cached texture once more after it settles, without
        // blocking input or running a permanent render loop.
        let mut refresh_at = Some(SDL_GetTicks() + 350);
        loop {
            let refresh = refresh_at.is_some_and(|t| SDL_GetTicks() >= t);
            if redraw {
                let mut surface = state.draw(host, windows, &results, height)?;
                super::display::upload_surface(picker.texture, &mut surface)?;
            }
            if redraw || refresh {
                ensure!(
                    SDL_RenderClear(r)
                        && SDL_RenderTexture(r, picker.texture, null(), null())
                        && SDL_RenderPresent(r),
                    error()
                );
                redraw = false;
                if refresh {
                    refresh_at = None;
                }
            }
            let mut e: SDL_Event = std::mem::zeroed();
            if let Some(deadline) = refresh_at {
                let timeout = deadline.saturating_sub(SDL_GetTicks()) as i32;
                if !SDL_WaitEventTimeout(&mut e, timeout) {
                    continue;
                }
            } else {
                ensure!(SDL_WaitEvent(&mut e), error());
            }
            let old = state.selected;
            let mut edit = false;
            let n = results.len();
            match SDL_EventType(e.r#type) {
                SDL_EVENT_QUIT | SDL_EVENT_WINDOW_CLOSE_REQUESTED => return Ok(None),
                SDL_EVENT_WINDOW_EXPOSED
                | SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED
                | SDL_EVENT_WINDOW_RESTORED
                | SDL_EVENT_WINDOW_SHOWN => redraw = true,
                SDL_EVENT_TEXT_INPUT if !e.text.text.is_null() => {
                    state
                        .query
                        .push_str(&CStr::from_ptr(e.text.text).to_string_lossy());
                    edit = true;
                }
                SDL_EVENT_KEY_DOWN => match e.key.key {
                    SDLK_ESCAPE => return Ok(None),
                    SDLK_RETURN | SDLK_KP_ENTER if n > 0 => {
                        return Ok(Some(results[state.selected]));
                    }
                    SDLK_BACKSPACE => {
                        state.query.pop();
                        edit = true;
                    }
                    SDLK_DOWN => state.move_to(old + 1, n),
                    SDLK_UP => state.move_to(old.saturating_sub(1), n),
                    _ => {}
                },
                SDL_EVENT_MOUSE_WHEEL => state.move_to(
                    if e.wheel.y < 0. {
                        old + 1
                    } else {
                        old.saturating_sub(1)
                    },
                    n,
                ),
                SDL_EVENT_MOUSE_MOTION | SDL_EVENT_MOUSE_BUTTON_DOWN => {
                    let click = e.r#type == SDL_EVENT_MOUSE_BUTTON_DOWN.0;
                    let (x, y) = if click {
                        (e.button.x, e.button.y)
                    } else {
                        (e.motion.x, e.motion.y)
                    };
                    let (mut a, mut b) = (0., 0.);
                    if SDL_RenderCoordinatesFromWindow(r, x, y, &mut a, &mut b)
                        && a >= 10.
                        && a < (W - 10) as f32
                        && b >= TOP as f32
                    {
                        let row = (b as i32 - TOP) / ROW;
                        let i = state.offset + row as usize;
                        if row < VISIBLE as i32 && i < n {
                            state.move_to(i, n);
                            if click && e.button.button == 1 {
                                return Ok(Some(results[i]));
                            }
                        }
                    }
                }
                _ => {}
            }
            if edit {
                results = matches(windows, &state.query);
                state.move_to(0, results.len());
            }
            redraw |= edit || state.selected != old;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search() {
        let windows = [Window {
            bundle: String::new(),
            icon: Vec::new(),
            id: 1,
            pid: 2,
            app: "Finder".into(),
            title: "Downloads".into(),
        }];
        assert_eq!(matches(&windows, "down FIND"), [0]);
        assert!(matches(&windows, "safari").is_empty());
        let mut state = Selection::default();
        state.move_to(10, 14);
        assert_eq!(state.offset, 4);
        state.move_to(1, 3);
        assert_eq!(state.offset, 1);
    }
}
