use crate::protocol::*;
use sdl3_sys::everything::*;

// SDL delivers logical symbols after Kanata. Values are Apple virtual key codes.
pub fn mac_key(key: SDL_Keycode) -> Option<i32> {
    Some(match key {
        SDLK_A => 0,
        SDLK_S => 1,
        SDLK_D => 2,
        SDLK_F => 3,
        SDLK_H => 4,
        SDLK_G => 5,
        SDLK_Z => 6,
        SDLK_X => 7,
        SDLK_C => 8,
        SDLK_V => 9,
        SDLK_B => 11,
        SDLK_Q => 12,
        SDLK_W => 13,
        SDLK_E => 14,
        SDLK_R => 15,
        SDLK_Y => 16,
        SDLK_T => 17,
        SDLK_1 => 18,
        SDLK_2 => 19,
        SDLK_3 => 20,
        SDLK_4 => 21,
        SDLK_6 => 22,
        SDLK_5 => 23,
        SDLK_EQUALS => 24,
        SDLK_9 => 25,
        SDLK_7 => 26,
        SDLK_MINUS => 27,
        SDLK_8 => 28,
        SDLK_0 => 29,
        SDLK_RIGHTBRACKET => 30,
        SDLK_O => 31,
        SDLK_U => 32,
        SDLK_LEFTBRACKET => 33,
        SDLK_I => 34,
        SDLK_P => 35,
        SDLK_RETURN => 36,
        SDLK_L => 37,
        SDLK_J => 38,
        SDLK_APOSTROPHE => 39,
        SDLK_K => 40,
        SDLK_SEMICOLON => 41,
        SDLK_BACKSLASH => 42,
        SDLK_COMMA => 43,
        SDLK_SLASH => 44,
        SDLK_N => 45,
        SDLK_M => 46,
        SDLK_PERIOD => 47,
        SDLK_TAB => 48,
        SDLK_SPACE => 49,
        SDLK_GRAVE => 50,
        SDLK_BACKSPACE => 51,
        SDLK_ESCAPE => 53,
        SDLK_RGUI => 54,
        SDLK_LGUI => 55,
        SDLK_LSHIFT => 56,
        SDLK_LALT => 58,
        SDLK_LCTRL => 59,
        SDLK_RSHIFT => 60,
        SDLK_RALT => 61,
        SDLK_RCTRL => 62,
        SDLK_F5 => 96,
        SDLK_F6 => 97,
        SDLK_F7 => 98,
        SDLK_F3 => 99,
        SDLK_F8 => 100,
        SDLK_F9 => 101,
        SDLK_F11 => 103,
        SDLK_F10 => 109,
        SDLK_F12 => 111,
        SDLK_HOME => 115,
        SDLK_PAGEUP => 116,
        SDLK_DELETE => 117,
        SDLK_F4 => 118,
        SDLK_END => 119,
        SDLK_F2 => 120,
        SDLK_PAGEDOWN => 121,
        SDLK_F1 => 122,
        SDLK_LEFT => 123,
        SDLK_RIGHT => 124,
        SDLK_DOWN => 125,
        SDLK_UP => 126,
        _ => return None,
    })
}
pub fn mods(m: SDL_Keymod) -> i32 {
    let mut flags = 0;
    for (mask, bit) in [
        (SDL_KMOD_SHIFT, SHIFT),
        (SDL_KMOD_CTRL, CONTROL),
        (SDL_KMOD_ALT, OPTION),
        (SDL_KMOD_GUI, COMMAND),
    ] {
        if m.0 & mask.0 != 0 {
            flags |= bit;
        }
    }
    flags
}
pub fn verify() -> bool {
    mac_key(SDLK_LGUI) == Some(55)
        && mac_key(SDLK_C) == Some(8)
        && mods(SDL_KMOD_LGUI) == COMMAND
        && mac_key(SDLK_A) == Some(0)
        && mac_key(SDLK_T) == Some(17)
        && mac_key(SDLK_Y) == Some(16)
        && mac_key(SDLK_LEFT) == Some(123)
        && mods(SDL_KMOD_LCTRL | SDL_KMOD_RSHIFT) == CONTROL | SHIFT
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    Key(SDL_Keycode),
    Move,
    Close,
    Gap,
}
use Cap::*;
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub struct Keyboard {
    pub open: bool,
    pub bottom: bool,
    pub caps: bool,
    pub flags: i32,
    pub hover: Option<Cap>,
    pub pressed: Option<Cap>,
}

#[derive(Clone, Copy)]
pub struct Rect(pub f64, pub f64, pub f64, pub f64);
impl Rect {
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.0 && y >= self.1 && x < self.0 + self.2 && y < self.1 + self.3
    }
}
pub struct Keycap {
    pub cap: Cap,
    pub normal: String,
    pub shifted: String,
    pub rect: Rect,
}
pub fn layout() -> &'static [Keycap] {
    static CAPS: std::sync::OnceLock<Vec<Keycap>> = std::sync::OnceLock::new();
    CAPS.get_or_init(|| {
        let mut keys = Vec::new();
        let mut row = |y: i32, items: Vec<(SDL_Keycode, String, String, f64)>| {
            let mut x = 18.;
            for (key, normal, shifted, width) in items {
                keys.push(Keycap {
                    cap: Key(key),
                    normal,
                    shifted,
                    rect: Rect(x, 48. + 50. * y as f64, width - 6., 44.),
                });
                x += width;
            }
            debug_assert_eq!(x, 768.);
        };
        let special = |key, label: &str, w: f64| (key, label.to_owned(), label.to_owned(), w);
        let rows = [
            (
                "`1234567890-=",
                "~!@#$%^&*()_+",
                None,
                Some(special(SDLK_BACKSPACE, "Delete", 100.)),
            ),
            (
                "qwertyuiop[]\\",
                "QWERTYUIOP{}|",
                Some(special(SDLK_TAB, "Tab", 75.)),
                None,
            ),
            (
                "asdfghjkl;'",
                "ASDFGHJKL:\"",
                Some(special(SDLK_CAPSLOCK, "Caps", 90.)),
                Some(special(SDLK_RETURN, "Return", 110.)),
            ),
            (
                "zxcvbnm,./",
                "ZXCVBNM<>?",
                Some(special(SDLK_LSHIFT, "Shift", 115.)),
                Some(special(SDLK_RSHIFT, "Shift", 135.)),
            ),
        ];
        for (i, (plain, upper, left, right)) in rows.into_iter().enumerate() {
            let symbols = plain.chars().zip(upper.chars()).map(|(a, b)| {
                (
                    SDL_Keycode(a as u32),
                    a.to_string(),
                    b.to_string(),
                    if a == '\\' { 75. } else { 50. },
                )
            });
            row(
                i as i32,
                left.into_iter().chain(symbols).chain(right).collect(),
            );
        }
        row(
            4,
            vec![
                special(SDLK_ESCAPE, "Esc", 60.),
                special(SDLK_LCTRL, "Ctrl", 65.),
                special(SDLK_LALT, "Option", 75.),
                special(SDLK_LGUI, "Cmd", 75.),
                special(SDLK_SPACE, "Space", 275.),
                special(SDLK_LEFT, "←", 50.),
                special(SDLK_UP, "↑", 50.),
                special(SDLK_DOWN, "↓", 50.),
                special(SDLK_RIGHT, "→", 50.),
            ],
        );
        keys.push(Keycap {
            cap: Move,
            normal: "Move to bottom".into(),
            shifted: "Move to top".into(),
            rect: Rect(580., 9., 140., 32.),
        });
        keys.push(Keycap {
            cap: Close,
            normal: "×".into(),
            shifted: "×".into(),
            rect: Rect(728., 9., 34., 32.),
        });
        keys
    })
}
fn modifier(k: SDL_Keycode) -> i32 {
    match k {
        SDLK_LSHIFT | SDLK_RSHIFT => SHIFT,
        SDLK_LCTRL => CONTROL,
        SDLK_LALT => OPTION,
        SDLK_LGUI => COMMAND,
        _ => 0,
    }
}
impl Keyboard {
    pub fn reset(&mut self) {
        *self = Self {
            open: self.open,
            bottom: self.bottom,
            ..Self::default()
        }
    }
    pub fn bounds(&self, Size(w, h): Size) -> Rect {
        let (w, h) = (w as f64, h as f64);
        let scale = ((w - 140.) / 780.).min((h - 80.) / 310.).clamp(0.01, 1.);
        Rect(
            (w - 780. * scale) / 2.,
            if self.bottom {
                h - 310. * scale - 20.
            } else {
                52.
            },
            780. * scale,
            310. * scale,
        )
    }
    pub fn hit(&self, window: Size, x: f64, y: f64) -> Option<Cap> {
        if !self.open {
            return None;
        }
        let b = self.bounds(window);
        if !b.contains(x, y) {
            return None;
        }
        let (x, y) = ((x - b.0) * 780. / b.2, (y - b.1) * 310. / b.3);
        Some(
            layout()
                .iter()
                .find(|key| key.rect.contains(x, y))
                .map_or(Gap, |k| k.cap),
        )
    }
    pub fn active(&self, cap: Cap) -> bool {
        match cap {
            Key(SDLK_CAPSLOCK) => self.caps,
            Key(k) => self.flags & modifier(k) != 0,
            _ => false,
        }
    }
    pub fn shifted(&self, cap: Cap) -> bool {
        match cap {
            Move => self.bottom,
            Key(k) => (self.flags & SHIFT != 0) ^ (self.caps && (97..=122).contains(&k.0)),
            _ => false,
        }
    }
    pub fn click(&mut self, cap: Cap) -> Option<[Command; 2]> {
        match cap {
            Close => {
                self.open = false;
                self.reset()
            }
            Move => {
                self.bottom = !self.bottom;
                self.hover = None
            }
            Gap => {}
            Key(SDLK_CAPSLOCK) => self.caps = !self.caps,
            Key(k) if modifier(k) != 0 => self.flags ^= modifier(k),
            Key(k) => {
                let code = mac_key(k)?;
                let flags = self.flags & !SHIFT | i32::from(self.shifted(cap));
                self.flags = 0;
                return Some([
                    Command::Key(code, true, false, flags),
                    Command::Key(code, false, false, flags),
                ]);
            }
        }
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mapping() {
        assert!(verify());
        for key in layout() {
            if let Key(k) = key.cap {
                assert!(k == SDLK_CAPSLOCK || mac_key(k).is_some(), "{}", key.normal);
            }
        }
    }
    #[test]
    fn modifiers() {
        let mut k = Keyboard::default();
        k.click(Key(SDLK_CAPSLOCK));
        k.click(Key(SDLK_LSHIFT));
        assert_eq!(
            k.click(Key(SDLK_1)).unwrap()[0],
            Command::Key(18, true, false, 1)
        );
        assert_eq!(
            k.click(Key(SDLK_1)).unwrap()[0],
            Command::Key(18, true, false, 0)
        );
        assert_eq!(
            k.click(Key(SDLK_A)).unwrap()[0],
            Command::Key(0, true, false, 1)
        );
        k.click(Close);
        assert!(!k.caps);
    }
}
