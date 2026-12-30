use super::{
    Options,
    display::Display,
    keys::{Keyboard, mac_key, mods},
    overlay::{Action, Action::*, Bar, BlockedAction, BlockedBanner, BlockedKind},
    stream::Sender,
};
use crate::protocol::{COMMAND, CONTROL, Command};
use anyhow::Result;
use sdl3_sys::everything::*;
use std::{
    io::Write,
    os::unix::net::UnixStream,
    path::PathBuf,
    time::{Duration, Instant},
};

const UNLOCK_POINTER_RETRY: Duration = Duration::from_secs(1);
const UNLOCK_POINTER_WRITE_TIMEOUT: Duration = Duration::from_millis(50);

fn rfb_button_bit(button: u8) -> u8 {
    match button {
        1 => 1,
        2 => 2,
        3 => 4,
        _ => 0,
    }
}

struct UnlockPointer {
    path: PathBuf,
    stream: Option<UnixStream>,
    retry_after: Option<Instant>,
    mask: u8,
    last: (u16, u16),
}

impl UnlockPointer {
    fn new(options: &Options, allowed: bool) -> Option<Self> {
        if !allowed
            || !options.uses_main_display()
            || options.machine.id.is_empty()
            || std::env::var("FROSTLIGHT_UNLOCK_INPUT").as_deref() == Ok("0")
        {
            return None;
        }
        let path = crate::connection::client::directory()
            .ok()?
            .join(format!("unlock-{}.sock", options.machine.id));
        Some(Self::with_path(path))
    }

    fn with_path(path: PathBuf) -> Self {
        Self {
            path,
            stream: None,
            retry_after: None,
            mask: 0,
            last: (0, 0),
        }
    }

    fn connect(&mut self) -> Option<&mut UnixStream> {
        if self.stream.is_some() {
            return self.stream.as_mut();
        }
        if self
            .retry_after
            .is_some_and(|until| Instant::now() < until)
        {
            return None;
        }
        let connected = crate::connection::client::socket_file(&self.path)
            .ok()
            .and_then(|_| UnixStream::connect(&self.path).ok())
            .and_then(|stream| {
                crate::connection::client::check_peer(&stream).ok()?;
                stream
                    .set_write_timeout(Some(UNLOCK_POINTER_WRITE_TIMEOUT))
                    .ok()?;
                Some(stream)
            });
        if let Some(stream) = connected {
            self.retry_after = None;
            self.stream = Some(stream);
            self.stream.as_mut()
        } else {
            self.retry_after = Some(Instant::now() + UNLOCK_POINTER_RETRY);
            None
        }
    }

    fn send(&mut self, mask: u8, x: u16, y: u16) -> bool {
        let had_stream = self.stream.is_some();
        let line = format!("P {mask} {x} {y}\n");
        for attempt in 0..2 {
            let Some(stream) = self.connect() else {
                return false;
            };
            if stream.write_all(line.as_bytes()).is_ok() {
                return true;
            }
            self.stream = None;
            if attempt == 0 && had_stream && self.mask == 0 {
                // Retry once in case the unlock service restarted its socket.
                self.retry_after = None;
                continue;
            }
            self.mask = 0;
            self.retry_after = Some(Instant::now() + UNLOCK_POINTER_RETRY);
            return false;
        }
        false
    }

    fn button(&mut self, button: u8, down: bool, nx: i32, ny: i32) -> bool {
        let bit = rfb_button_bit(button);
        if bit == 0 {
            return false;
        }
        let (x, y) = (nx.clamp(0, 65_535) as u16, ny.clamp(0, 65_535) as u16);
        if down {
            if self.mask == 0 && !self.send(0, x, y) {
                return false;
            }
            let next = self.mask | bit;
            if self.send(next, x, y) {
                self.mask = next;
                self.last = (x, y);
                true
            } else {
                false
            }
        } else {
            if self.mask & bit == 0 {
                return false;
            }
            let next = self.mask & !bit;
            self.mask = next;
            self.last = (x, y);
            let _ = self.send(next, x, y);
            true
        }
    }

    fn drag(&mut self, nx: i32, ny: i32) -> bool {
        if self.mask == 0 {
            return false;
        }
        let (x, y) = (nx.clamp(0, 65_535) as u16, ny.clamp(0, 65_535) as u16);
        self.last = (x, y);
        self.send(self.mask, x, y)
    }

    fn release_all(&mut self) {
        if self.mask != 0 {
            let (x, y) = self.last;
            self.mask = 0;
            let _ = self.send(0, x, y);
        }
    }
}

impl Drop for UnlockPointer {
    fn drop(&mut self) {
        self.release_all();
    }
}

// The Mac accepts whole pixels, but a high-resolution wheel or touchpad can
// send a long sequence of events smaller than one pixel each.
#[derive(Default)]
struct WheelMotion {
    vertical: f64,
    horizontal: f64,
    modifiers: i32,
}

impl WheelMotion {
    fn pixels(&mut self, y: f32, x: f32, modifiers: i32) -> (i32, i32) {
        fn axis(remainder: &mut f64, delta: f32) -> i32 {
            let pixels = f64::from(delta) * 36.0 + *remainder;
            let whole = pixels.round_ties_even();
            *remainder = pixels - whole;
            whole as i32
        }
        if modifiers != self.modifiers {
            *self = Self::default();
            self.modifiers = modifiers;
        }
        (axis(&mut self.vertical, y), axis(&mut self.horizontal, x))
    }
}

pub struct Controls {
    pub bar: Bar,
    pub keyboard: Keyboard,
    pub blocked: Option<BlockedBanner>,
    pub local_cursor: bool,
    pub allowed: bool,
    bench: bool,
    local_buttons: u32,
    drops: Vec<std::path::PathBuf>,
    dragging: bool,
    wheel: WheelMotion,
    shortcut: Option<SDL_Keycode>,
    held_modifiers: SDL_Keymod,
    omarchy: bool,
    initial_capture: bool,
    // Last requested grab, so a rejected request is not repeated every frame.
    grab: Option<bool>,
    unlock_pointer: Option<UnlockPointer>,
}
#[derive(Default)]
pub struct Change {
    pub action: Option<Action>,
    pub repaint: bool,
    pub resized: bool,
}
fn shortcut(k: SDL_Keycode, m: SDL_Keymod) -> Option<Action> {
    if m.0 & SDL_KMOD_CTRL.0 == 0 || m.0 & SDL_KMOD_SHIFT.0 == 0 {
        return None;
    }
    match k {
        SDLK_M => Some(Mute),
        SDLK_RETURN => Some(Fullscreen),
        SDLK_ESCAPE | SDLK_F12 => Some(Disconnect),
        _ => None,
    }
}
// Discard offline input. Never replay clicks or keystrokes after reconnect.
#[derive(PartialEq, Debug)]
pub(super) enum Offline {
    Retry,
    Close,
    SignIn,
}

pub fn disconnected(delay: std::time::Duration) -> bool {
    offline(delay, false) == Offline::Close
}
pub(super) fn wait_event(timeout: i32) -> Option<SDL_Event> {
    unsafe {
        let mut e = std::mem::zeroed();
        SDL_WaitEventTimeout(&mut e, timeout).then_some(e)
    }
}
pub(super) fn closes(e: SDL_Event) -> bool {
    unsafe {
        match SDL_EventType(e.r#type) {
            SDL_EVENT_QUIT | SDL_EVENT_WINDOW_CLOSE_REQUESTED => true,
            SDL_EVENT_KEY_DOWN => matches!(shortcut(e.key.key, e.key.r#mod), Some(Disconnect)),
            _ => false,
        }
    }
}
pub(super) fn discard_pending() -> bool {
    // wait_event(0) stops at any SDL_EVENT_POLL_SENTINEL left behind by a prior
    // wait_event(timeout > 0), leaving events queued after the sentinel undrained.
    unsafe {
        SDL_PumpEvents();
        let mut e = std::mem::zeroed();
        let mut closed = false;
        while SDL_PeepEvents(&mut e, 1, SDL_GETEVENT, SDL_EVENT_FIRST.0, SDL_EVENT_LAST.0) > 0 {
            closed |= closes(e);
        }
        closed
    }
}
pub(super) fn offline(delay: std::time::Duration, offer: bool) -> Offline {
    let before = crate::clock::Tick::now();
    wait_offline(delay, offer, || {
        crate::clock::Tick::now().resumed_since(before)
    })
}

fn wait_offline(delay: std::time::Duration, offer: bool, resumed: impl Fn() -> bool) -> Offline {
    let start = std::time::Instant::now();
    while start.elapsed() < delay {
        let event = wait_event(20);
        if event.is_some_and(closes) {
            return Offline::Close;
        }
        // A waking click must not approve a pre-suspend sign-in offer.
        // Retry the connection and require a fresh lock response first.
        if resumed() {
            return Offline::Retry;
        }
        if let Some(e) = event {
            unsafe {
                match SDL_EventType(e.r#type) {
                    SDL_EVENT_KEY_DOWN if offer && !e.key.repeat && e.key.key == SDLK_RETURN => {
                        return Offline::SignIn;
                    }
                    SDL_EVENT_MOUSE_BUTTON_DOWN if offer && e.button.button == 1 => {
                        return Offline::SignIn;
                    }
                    _ => {}
                }
            }
        }
    }
    Offline::Retry
}
impl Controls {
    pub fn new(allowed: bool, options: &Options, muted: bool) -> Self {
        Self {
            bar: Bar {
                app: options.target.window().is_some(),
                expanded: !options.bench && options.target.window().is_none(),
                muted,
                keyboard: options.machine.settings.keyboard,
                full: false,
                toggle: allowed && !options.bench,
                capture: false,
                hover: None,
            },
            keyboard: Keyboard {
                open: options.machine.settings.keyboard,
                ..Default::default()
            },
            blocked: None,
            local_cursor: false,
            allowed,
            bench: options.bench,
            local_buttons: 0,
            drops: vec![],
            dragging: false,
            wheel: WheelMotion::default(),
            shortcut: None,
            held_modifiers: SDL_KMOD_NONE,
            omarchy: options.machine.settings.omarchy_shortcuts,
            initial_capture: options.target.window().is_some()
                && options.machine.settings.capture_shortcuts,
            grab: None,
            unlock_pointer: UnlockPointer::new(options, allowed),
        }
    }
    pub fn set_blocked(&mut self, kind: Option<BlockedKind>) -> bool {
        let next = kind.map(|kind| BlockedBanner {
            kind,
            hover: self
                .blocked
                .filter(|b| b.kind == kind)
                .and_then(|b| b.hover),
        });
        if self.blocked == next {
            return false;
        }
        self.blocked = next;
        true
    }
    fn key_modifiers(&mut self, k: &SDL_KeyboardEvent) -> i32 {
        let key = match k.key {
            SDLK_LCTRL => SDL_KMOD_LCTRL,
            SDLK_RCTRL => SDL_KMOD_RCTRL,
            SDLK_LGUI => SDL_KMOD_LGUI,
            SDLK_RGUI => SDL_KMOD_RGUI,
            _ => SDL_KMOD_NONE,
        };
        if k.down {
            self.held_modifiers.0 |= key.0;
        } else {
            self.held_modifiers.0 &= !key.0;
        }
        let mut flags = mods(k.r#mod);
        let super_held = self.held_modifiers.0 & SDL_KMOD_GUI.0 != 0;
        // Omarchy sends Super+A/C/X/V as a Ctrl modifier mask without a
        // Ctrl press. SDL Wayland sets both Ctrl bits for a mask-only Ctrl.
        // Keep physical Ctrl+C (interrupt) and modified chords intact.
        if self.omarchy
            && self.bar.app
            && matches!(k.key, SDLK_A | SDLK_C | SDLK_X | SDLK_V)
            && self.held_modifiers.0 & SDL_KMOD_CTRL.0 == 0
            && (super_held || k.r#mod.0 & SDL_KMOD_CTRL.0 == SDL_KMOD_CTRL.0)
            && flags & !COMMAND == CONTROL
        {
            flags = COMMAND;
        }
        // Restoring the compositor mask can leave the opposite GUI bit set
        // on the final Super release even though neither key is down.
        if self.omarchy && self.bar.app && !k.down && key.0 & SDL_KMOD_GUI.0 != 0 && !super_held {
            flags &= !COMMAND;
        }
        flags
    }
    pub fn dispatch(
        &mut self,
        d: &Display,
        tx: &Sender,
        event: Option<SDL_Event>,
    ) -> Result<Change> {
        let mut change = if let Some(event) = event {
            self.handle(d, tx, event)?
        } else {
            Change::default()
        };
        // Wayland confirms fullscreen asynchronously. Compositor shortcuts
        // can also change it independently of our fullscreen button.
        let full = d.full();
        let capture = self.windowed_capture(d);
        let grab = self.allowed && !self.bench && (capture || full);
        // Entering or leaving fullscreen retries a previously rejected request once.
        if full != self.bar.full && d.grabbed() != grab {
            self.grab = None;
        }
        if self.grab != Some(grab) {
            d.keyboard_grab(grab);
            self.grab = Some(grab);
            change.repaint = true;
        }
        change.repaint |= self.bar.full != full || d.expire_grab_notice();
        self.bar.full = full;
        change.repaint |= self.bar.capture != d.grabbed();
        self.bar.capture = d.grabbed();
        Ok(change)
    }
    fn windowed_capture(&self, d: &Display) -> bool {
        d.capture_choice.get().unwrap_or_else(|| {
            d.capture_choice.set(Some(self.initial_capture));
            self.initial_capture
        })
    }
    fn pointer(&self, d: &Display, tx: &Sender, x: f32, y: f32, drag: bool) -> Result<bool> {
        let Some((x, y)) = d.pointer(x, y, drag) else {
            return Ok(false);
        };
        if self.allowed {
            tx.send(Command::Move(x, y, mods(unsafe { SDL_GetModState() })))?;
        }
        Ok(true)
    }
    fn send(&self, tx: &Sender, cmd: Command) -> Result<()> {
        if self.allowed {
            tx.send(cmd)
        } else {
            Ok(())
        }
    }
    fn clear_hover(&mut self) {
        self.bar.hover = None;
        if let Some(banner) = &mut self.blocked {
            banner.hover = None;
        }
        self.keyboard.hover = None;
    }
    fn maybe_drag_out(&mut self, tx: &Sender) -> Result<()> {
        if self.dragging && tx.transfers() {
            self.send(tx, Command::DragOut)?;
            self.dragging = false;
        }
        Ok(())
    }
    fn on_key(&mut self, tx: &Sender, k: SDL_KeyboardEvent, change: &mut Change) -> Result<()> {
        let flags = self.key_modifiers(&k);
        if self.bar.app && k.down && k.key == SDLK_Q && k.r#mod.0 & SDL_KMOD_GUI.0 != 0 {
            change.action = Some(Disconnect);
        } else if self.shortcut == Some(k.key) {
            if !k.down {
                self.shortcut = None
            }
        } else if k.down
            && !k.repeat
            && let Some(a) = shortcut(k.key, k.r#mod)
        {
            change.action = Some(a);
            self.shortcut = Some(k.key);
        } else if tx.transfers() && k.key == SDLK_V && k.down && flags == COMMAND {
            self.shortcut = Some(k.key);
            if !k.repeat {
                tx.paste(None)?;
            }
        } else if let Some(code) = mac_key(k.key) {
            self.send(tx, Command::Key(code, k.down, k.repeat, flags))?;
        }
        Ok(())
    }
    fn unlock_button(&mut self, button: u8, down: bool, nx: i32, ny: i32) -> bool {
        if !self.allowed {
            return false;
        }
        self.unlock_pointer
            .as_mut()
            .is_some_and(|p| p.button(button, down, nx, ny))
    }
    fn unlock_drag(&mut self, nx: i32, ny: i32) -> bool {
        if !self.allowed {
            return false;
        }
        self.unlock_pointer
            .as_mut()
            .is_some_and(|p| p.drag(nx, ny))
    }
    fn on_motion(&mut self, d: &Display, tx: &Sender, m: SDL_MouseMotionEvent) -> Result<()> {
        let size = d.window_size();
        let (x, y) = (m.x as f64, m.y as f64);
        self.keyboard.hover = self.keyboard.hit(size, x, y);
        if self.local_buttons != 0 {
            return Ok(());
        }
        let drag = m.state.0 != 0;
        if drag && (m.x < 0. || m.y < 0. || m.x >= size.0 as f32 || m.y >= size.1 as f32) {
            self.maybe_drag_out(tx)?;
        }
        self.bar.hover = (!drag).then(|| self.bar.hit(size, x, y)).flatten();
        let over_banner = if let Some(banner) = &mut self.blocked {
            banner.hover = (!drag).then(|| banner.hit(size, x, y)).flatten();
            !drag && banner.contains(size, x, y)
        } else {
            false
        };
        let mapped = d.pointer(m.x, m.y, drag);
        if let Some((nx, ny)) = mapped {
            let sent_unlock = drag && self.unlock_drag(nx, ny);
            if !sent_unlock && self.allowed {
                tx.send(Command::Move(nx, ny, mods(unsafe { SDL_GetModState() })))?;
            }
        }
        self.local_cursor = self.bar.hover.is_some()
            || over_banner
            || (!drag && self.keyboard.hover.is_some())
            || mapped.is_none();
        Ok(())
    }
    fn on_button(
        &mut self,
        d: &Display,
        tx: &Sender,
        b: SDL_MouseButtonEvent,
        change: &mut Change,
    ) -> Result<()> {
        let size = d.window_size();
        let (x, y) = (b.x as f64, b.y as f64);
        let cap = self.keyboard.hit(size, x, y);
        let action = self.bar.hit(size, x, y);
        let over_banner = self.blocked.is_some_and(|banner| banner.contains(size, x, y));
        let mask = 1u32.checked_shl(b.button as u32).unwrap_or(0);
        if !b.down && self.local_buttons & mask != 0 {
            self.local_buttons &= !mask;
            if b.button == 1
                && let Some(pressed) = self.keyboard.pressed.take()
                && cap == Some(pressed)
                && let Some(pair) = self.keyboard.click(pressed)
            {
                if tx.transfers()
                    && matches!(pair[0], Command::Key(9, true, _, crate::protocol::COMMAND))
                {
                    tx.paste(None)?;
                } else {
                    for cmd in pair {
                        self.send(tx, cmd)?;
                    }
                }
            }
        } else if b.down && (cap.is_some() || action.is_some() || over_banner) {
            self.local_buttons |= mask;
            self.local_cursor = true;
            if b.button == 1 {
                if over_banner {
                    match self.blocked.and_then(|banner| banner.hit(size, x, y)) {
                        Some(BlockedAction::Focus) => self.send(tx, Command::Focus)?,
                        Some(BlockedAction::Admit) => self.send(tx, Command::Group)?,
                        Some(BlockedAction::Dismiss) => self.blocked = None,
                        None => {}
                    }
                } else {
                    self.keyboard.hover = cap;
                    self.keyboard.pressed = cap;
                    change.action = action;
                }
            }
        } else if let Some((nx, ny)) = d.pointer(b.x, b.y, !b.down)
            && (1..=3).contains(&b.button)
        {
            if b.button == 1 {
                self.dragging = b.down;
            }
            if !self.unlock_button(b.button, b.down, nx, ny) && self.allowed {
                let m = mods(unsafe { SDL_GetModState() });
                tx.send(Command::Move(nx, ny, m))?;
                tx.send(Command::Button(
                    [0, 0, 2, 1][b.button as usize],
                    b.down,
                    b.clicks as i32,
                    m,
                ))?;
            }
        }
        Ok(())
    }
    fn on_wheel(&mut self, d: &Display, tx: &Sender, w: SDL_MouseWheelEvent) -> Result<()> {
        let size = d.window_size();
        let (x, y) = (w.mouse_x as f64, w.mouse_y as f64);
        let over_ui = self.bar.hit(size, x, y).is_some()
            || self.blocked.is_some_and(|banner| banner.contains(size, x, y))
            || self.keyboard.hit(size, x, y).is_some();
        if !over_ui && self.pointer(d, tx, w.mouse_x, w.mouse_y, false)? {
            let modifiers = mods(unsafe { SDL_GetModState() });
            let (dy, dx) = self.wheel.pixels(w.y, w.x, modifiers);
            if (dy, dx) != (0, 0) {
                self.send(tx, Command::Wheel(dy, dx, modifiers))?;
            }
        }
        Ok(())
    }
    fn handle(&mut self, d: &Display, tx: &Sender, e: SDL_Event) -> Result<Change> {
        let before = (self.bar, self.keyboard, self.blocked);
        let mut change = Change::default();
        // Only read the union member selected by SDL's event tag.
        match SDL_EventType(unsafe { e.r#type }) {
            SDL_EVENT_QUIT | SDL_EVENT_WINDOW_CLOSE_REQUESTED => change.action = Some(Disconnect),
            SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED
            | SDL_EVENT_WINDOW_RESIZED
            | SDL_EVENT_WINDOW_RESTORED
            | SDL_EVENT_WINDOW_DISPLAY_CHANGED
            | SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED => {
                change.resized = true;
                change.repaint = true;
            }
            SDL_EVENT_WINDOW_EXPOSED | SDL_EVENT_WINDOW_FOCUS_GAINED => change.repaint = true,
            SDL_EVENT_WINDOW_MOUSE_LEAVE => {
                self.wheel = WheelMotion::default();
                self.maybe_drag_out(tx)?;
                self.local_cursor = true;
                self.clear_hover();
                self.keyboard.pressed = None;
            }
            SDL_EVENT_WINDOW_FOCUS_LOST => {
                self.wheel = WheelMotion::default();
                self.drops.clear();
                self.shortcut = None;
                self.held_modifiers = SDL_KMOD_NONE;
                self.dragging = false;
                self.local_buttons = 0;
                if let Some(p) = &mut self.unlock_pointer {
                    p.release_all();
                }
                self.keyboard.reset();
                self.clear_hover();
                change.repaint = true;
                if self.allowed {
                    // Wayland can deliver a leave/enter pair after completing a
                    // drop. Check the current owner, not just the queued leave.
                    let restored = unsafe {
                        let focus = SDL_GetKeyboardFocus();
                        !focus.is_null() && SDL_GetWindowID(focus) == e.window.windowID
                    };
                    tx.focus_lost(restored)?;
                }
            }
            SDL_EVENT_DROP_BEGIN => self.drops.clear(),
            SDL_EVENT_DROP_FILE if tx.transfers() => {
                let file = unsafe { e.drop.data };
                if !file.is_null()
                    && self.drops.len() <= 64
                    && let Ok(path) = unsafe { std::ffi::CStr::from_ptr(file) }.to_str()
                {
                    self.drops.push(path.into());
                }
            }
            SDL_EVENT_DROP_COMPLETE if tx.transfers() && !self.drops.is_empty() => {
                if self.bar.app {
                    self.send(tx, Command::Focus)?;
                }
                tx.paste(Some(std::mem::take(&mut self.drops)))?;
            }
            SDL_EVENT_KEY_DOWN | SDL_EVENT_KEY_UP => {
                self.on_key(tx, unsafe { e.key }, &mut change)?;
            }
            SDL_EVENT_MOUSE_MOTION if !self.bench => {
                self.on_motion(d, tx, unsafe { e.motion })?;
            }
            SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_BUTTON_UP if !self.bench => {
                self.on_button(d, tx, unsafe { e.button }, &mut change)?;
            }
            SDL_EVENT_MOUSE_WHEEL if !self.bench => {
                self.on_wheel(d, tx, unsafe { e.wheel })?;
            }
            _ => {}
        }
        match change.action {
            Some(Fold) => {
                self.bar.expanded = !self.bar.expanded;
                self.bar.hover = None;
            }
            Some(KeyboardToggle) => {
                self.keyboard.open = !self.keyboard.open;
                self.keyboard.reset();
            }
            Some(Fullscreen) => {
                self.send(tx, Command::Reset)?;
                d.toggle()?;
                self.bar.hover = None;
                change.repaint = true;
            }
            Some(Refocus) if self.allowed && !self.bench => {
                // Fullscreen keeps capture on and preserves the windowed choice.
                let raise = if d.full() {
                    true
                } else {
                    // Toggle from the visible state so the user can retry a rejected request.
                    let enable = !d.grabbed();
                    d.capture_choice.set(Some(enable));
                    enable
                };
                // Apply the explicit action even if the same request was rejected before.
                self.grab = None;
                if raise && self.bar.app {
                    self.send(tx, Command::Focus)?;
                }
            }
            Some(Mute) => change.repaint = true,
            _ => {}
        }
        self.bar.keyboard = self.keyboard.open;
        change.repaint |= before != (self.bar, self.keyboard, self.blocked);
        Ok(change)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Size;
    use crate::viewer::{audio::Audio, display::Sdl, stream::Stream};
    use std::{
        io::{BufRead, BufReader, Write},
        net::Shutdown,
        os::unix::net::UnixStream,
        thread,
    };

    fn click(c: &mut Controls, d: &Display, tx: &Sender, x: f32, y: f32, release: f32) {
        for (down, x) in [(true, x), (false, release)] {
            let e = SDL_Event {
                button: SDL_MouseButtonEvent {
                    r#type: if down {
                        SDL_EVENT_MOUSE_BUTTON_DOWN
                    } else {
                        SDL_EVENT_MOUSE_BUTTON_UP
                    },
                    button: 1,
                    down,
                    x,
                    y,
                    ..Default::default()
                },
            };
            c.handle(d, tx, e).unwrap();
        }
    }

    #[test]
    fn focus_toggle_uses_launcher_default_for_interactive_streams() {
        use super::super::{apps::Window, options::Target};
        for enabled in [false, true] {
            for app in [false, true] {
                let mut o = Options::default();
                o.machine.settings.capture_shortcuts = enabled;
                if app {
                    o.target = Target::Window(Window {
                        id: 1,
                        pid: 1,
                        app: String::new(),
                        title: String::new(),
                        bundle: String::new(),
                        icon: vec![],
                    });
                }
                let c = Controls::new(true, &o, false);
                assert!(c.bar.toggle && !c.bar.capture);
                assert_eq!(c.initial_capture, app && enabled);
                assert!(!Controls::new(false, &o, false).bar.toggle);
                o.bench = true;
                assert!(!Controls::new(true, &o, false).bar.toggle);
            }
        }
    }

    fn check_focus_toggle(expect: &mut impl FnMut(&str) -> Result<()>, tx: &Sender) -> Result<()> {
        let mut app = Options::default();
        app.target = super::super::options::Target::Window(super::super::apps::Window {
            id: 1,
            pid: 1,
            app: String::new(),
            title: String::new(),
            bundle: String::new(),
            icon: vec![],
        });
        let d = Display::new(Size(2880, 1864), true, true, false, false, None)?;
        let focus = |c: &mut Controls| {
            c.bar.expanded = true;
            let size = d.window_size();
            let x = (size.0 - 36) as f32;
            let y = size.1 as f32 / 2. - 95.;
            assert_eq!(c.bar.hit(size, x as f64, y as f64), Some(Refocus));
            click(c, &d, tx, x, y, x);
        };
        let state = |c: &Controls, on: bool| {
            assert_eq!(c.bar.capture, on);
            assert_eq!(d.grabbed(), on);
        };
        let mut c = Controls::new(true, &app, false);
        c.dispatch(&d, tx, None)?;
        state(&c, false);

        // Enabling raises the app; disabling only releases capture.
        focus(&mut c);
        expect("I 1 F")?;
        assert!(c.dispatch(&d, tx, None)?.repaint);
        state(&c, true);
        let other = Display::new(Size(2880, 1864), true, true, false, false, None)?;
        let mut separate = Controls::new(true, &app, false);
        separate.dispatch(&other, tx, None)?;
        assert!(!separate.bar.capture);
        drop(other);

        // A reconnect releases the grab. A rejected restoration keeps the preference.
        d.keyboard_grab(false);
        d.reject_grab.set(true);
        let mut rejected = Controls::new(true, &app, false);
        rejected.dispatch(&d, tx, None)?;
        state(&rejected, false);
        assert_eq!(d.capture_choice.get(), Some(true));
        d.reject_grab.set(false);
        let mut c = Controls::new(true, &app, false);
        c.dispatch(&d, tx, None)?;
        state(&c, true);

        focus(&mut c);
        expect("")?;
        c.dispatch(&d, tx, None)?;
        state(&c, false);

        // Reconnecting keeps an explicit off choice even when the default is on.
        app.machine.settings.capture_shortcuts = true;
        d.keyboard_grab(false);
        let mut c = Controls::new(true, &app, false);
        c.dispatch(&d, tx, None)?;
        state(&c, false);

        // Fullscreen captures regardless of the windowed choice.
        for windowed in [false, true] {
            if windowed {
                focus(&mut c);
                expect("I 1 F")?;
                c.dispatch(&d, tx, None)?;
            }
            state(&c, windowed);
            d.toggle()?;
            c.dispatch(&d, tx, None)?;
            assert!(c.bar.full);
            state(&c, true);
            focus(&mut c);
            expect("I 1 F")?;
            d.toggle()?;
            c.dispatch(&d, tx, None)?;
            assert!(!c.bar.full);
            state(&c, windowed);
        }

        // A rejected click leaves the displayed state unchanged and can be retried.
        focus(&mut c);
        expect("")?;
        c.dispatch(&d, tx, None)?;
        state(&c, false);
        d.reject_grab.set(true);
        focus(&mut c);
        expect("I 1 F")?;
        c.dispatch(&d, tx, None)?;
        state(&c, false);
        d.reject_grab.set(false);
        focus(&mut c);
        expect("I 1 F")?;
        c.dispatch(&d, tx, None)?;
        state(&c, true);

        // Entering fullscreen retries capture even if the windowed request failed.
        focus(&mut c);
        expect("")?;
        c.dispatch(&d, tx, None)?;
        state(&c, false);
        d.reject_grab.set(true);
        focus(&mut c);
        expect("I 1 F")?;
        c.dispatch(&d, tx, None)?;
        state(&c, false);
        d.reject_grab.set(false);
        d.toggle()?;
        c.dispatch(&d, tx, None)?;
        assert!(c.bar.full);
        state(&c, true);
        d.toggle()?;
        c.dispatch(&d, tx, None)?;
        state(&c, true);

        // Desktop streams toggle capture without sending a focus command.
        let d2 = Display::new(Size(2880, 1864), true, true, false, false, None)?;
        let desktop = Options::default();
        let mut c = Controls::new(true, &desktop, false);
        c.dispatch(&d2, tx, None)?;
        let click_desktop = |c: &mut Controls| {
            let size = d2.window_size();
            let x = (size.0 - 36) as f32;
            let y = size.1 as f32 / 2. - 95.;
            click(c, &d2, tx, x, y, x);
        };
        click_desktop(&mut c);
        expect("")?;
        c.dispatch(&d2, tx, None)?;
        assert!(c.bar.capture && d2.grabbed());

        // Failed release preserves the windowed choice for the next automatic transition.
        d2.reject_grab.set(true);
        click_desktop(&mut c);
        c.dispatch(&d2, tx, None)?;
        assert!(c.bar.capture && d2.grabbed());
        assert_eq!(d2.capture_choice.get(), Some(false));
        d2.reject_grab.set(false);
        click_desktop(&mut c);
        c.dispatch(&d2, tx, None)?;
        assert!(!c.bar.capture && !d2.grabbed());

        // A rejected fullscreen request can be retried from the toolbar.
        d2.reject_grab.set(true);
        d2.toggle()?;
        c.dispatch(&d2, tx, None)?;
        assert!(c.bar.full && !c.bar.capture);
        d2.reject_grab.set(false);
        click_desktop(&mut c);
        expect("")?;
        c.dispatch(&d2, tx, None)?;
        assert!(c.bar.capture && d2.grabbed());
        d2.reject_grab.set(true);
        d2.toggle()?;
        c.dispatch(&d2, tx, None)?;
        assert!(!c.bar.full && c.bar.capture);
        assert_eq!(d2.capture_choice.get(), Some(false));
        d2.reject_grab.set(false);

        // View-only streams neither show the toggle nor capture shortcuts.
        let mut view_only = Controls::new(false, &app, false);
        view_only.dispatch(&d2, tx, None)?;
        assert!(!view_only.bar.toggle && !view_only.bar.capture && !d2.grabbed());

        // A new window uses the saved launcher default.
        let fresh = Display::new(Size(2880, 1864), true, true, false, false, None)?;
        let mut initial = Controls::new(true, &app, false);
        initial.dispatch(&fresh, tx, None)?;
        assert!(initial.bar.capture && fresh.grabbed());
        Ok(())
    }

    #[test]
    fn fractional_wheel_motion_matches_whole_steps() {
        let mut wheel = WheelMotion::default();
        let mut total = (0, 0);
        for _ in 0..64 {
            let (dy, dx) = wheel.pixels(1.0 / 64.0, -1.0 / 128.0, 0);
            total.0 += dy;
            total.1 += dx;
        }
        assert_eq!(total, (36, -18));
        assert_eq!(wheel.pixels(-1.0, 1.0, 0), (-36, 36));
    }

    #[test]
    fn wayland_value120_steps_preserve_motion_and_idle_axis() {
        let mut wheel = WheelMotion::default();
        let mut total = 0;
        for _ in 0..120 {
            let (dy, dx) = wheel.pixels(1.0 / 120.0, 0.0, 0);
            assert_eq!(dx, 0);
            total += dy;
        }
        assert_eq!(total, 36);
        assert_eq!(wheel.pixels(0.0, 1.0 / 8.0, 0), (0, 4));
        assert_eq!(wheel.pixels(-1.0, 0.0, 0), (-36, 0));
        assert_eq!(wheel.pixels(0.0, -1.0 / 8.0, 0), (0, -4));
    }

    #[test]
    fn wheel_remainders_do_not_cross_modifiers() {
        let mut wheel = WheelMotion::default();
        let fine = 1.0 / 128.0;
        assert_eq!(wheel.pixels(fine, 0.0, 0), (0, 0));
        assert_eq!(wheel.pixels(fine, 0.0, 1), (0, 0));
        assert_eq!(wheel.pixels(fine, 0.0, 1), (1, 0));
    }

    #[test]
    fn compositor_edit_shortcuts_preserve_physical_control() {
        let mut c = Controls::new(true, &Options::default(), false);
        let event = |key, down, mods| SDL_KeyboardEvent {
            key,
            down,
            r#mod: mods,
            ..Default::default()
        };
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_CTRL)),
            CONTROL
        );
        c.bar.app = true;
        assert!(!c.omarchy);
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_CTRL)),
            CONTROL
        );
        c.omarchy = true;
        for key in [SDLK_A, SDLK_C, SDLK_X, SDLK_V] {
            for down in [true, false] {
                assert_eq!(c.key_modifiers(&event(key, down, SDL_KMOD_CTRL)), COMMAND);
            }
        }
        assert_eq!(
            c.key_modifiers(&event(SDLK_LGUI, true, SDL_KMOD_LGUI)),
            COMMAND
        );
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_LCTRL)),
            COMMAND
        );
        assert_eq!(c.key_modifiers(&event(SDLK_LGUI, false, SDL_KMOD_RGUI)), 0);
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_LCTRL)),
            CONTROL
        );
        assert_eq!(
            c.key_modifiers(&event(SDLK_T, true, SDL_KMOD_CTRL)),
            CONTROL
        );
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_CTRL | SDL_KMOD_SHIFT)),
            CONTROL | crate::protocol::SHIFT
        );
        c.key_modifiers(&event(SDLK_LCTRL, true, SDL_KMOD_LCTRL));
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_CTRL)),
            CONTROL
        );
        assert_eq!(
            c.key_modifiers(&event(SDLK_C, true, SDL_KMOD_LCTRL | SDL_KMOD_LGUI)),
            CONTROL | COMMAND
        );
    }

    #[test]
    fn offscreen_session() -> Result<()> {
        // Never open a visible window or connect to a real user session in tests.
        unsafe {
            SDL_SetHintWithPriority(
                SDL_HINT_VIDEO_DRIVER,
                c"offscreen".as_ptr(),
                SDL_HINT_OVERRIDE,
            );
            SDL_SetHintWithPriority(SDL_HINT_AUDIO_DRIVER, c"dummy".as_ptr(), SDL_HINT_OVERRIDE);
        }
        let _sdl = Sdl::init(false)?;
        let mut d = Display::new(Size(2880, 1864), true, true, false, false, None)?;
        let mut c = Controls::new(true, &Options::default(), false);
        let (socket, mut peer) = UnixStream::pair()?;
        peer.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
        let tx = Sender::start(&socket, false)?;
        tx.presented(1);
        let mut lines = BufReader::new(&peer).lines();
        assert_eq!(lines.next().unwrap()?, "PING 1");
        tx.pong(1);
        let mut ping = 1;
        // A heartbeat can land between any two commands on a slow builder.
        // A known FIFO marker proves silence without guessing a timeout.
        let mut expect = |commands: &str| -> Result<()> {
            tx.send(Command::Mute(false))?;
            for expected in commands.lines().chain(["I 1 U 0"]) {
                loop {
                    let line = lines.next().expect("writer stopped")?;
                    if line.starts_with("PING ") {
                        ping += 1;
                        assert_eq!(line, format!("PING {ping}"));
                        tx.pong(ping);
                    } else {
                        assert_eq!(line, expected);
                        break;
                    }
                }
            }
            Ok(())
        };
        d.reconnecting("Reconnecting to Mac…")?;
        d.reconnecting("Unlock the Mac to resume")?;
        d.reconnecting("Mac locked · Click to sign in")?;
        let wait = std::time::Duration::from_millis(50);
        let offline_click = || unsafe {
            let mut e: SDL_Event = std::mem::zeroed();
            e.r#type = SDL_EVENT_MOUSE_BUTTON_DOWN.0;
            e.button.button = 1;
            assert!(SDL_PushEvent(&mut e));
        };
        offline_click();
        assert_eq!(offline(wait, false), Offline::Retry);
        // Leave an SDL poll sentinel ahead of the next click, as a real wait_event loop does.
        offline_click();
        assert!(wait_event(20).is_some());
        offline_click();
        assert!(!discard_pending());
        assert_eq!(offline(wait, true), Offline::Retry);
        offline_click();
        assert_eq!(wait_offline(wait, true, || true), Offline::Retry);
        assert_eq!(offline(wait, true), Offline::Retry);
        offline_click();
        assert_eq!(offline(wait, true), Offline::SignIn);
        // The sign-in click is consumed locally and cannot fire twice.
        assert_eq!(offline(wait, true), Offline::Retry);
        let Size(w, h) = d.window_size();
        assert_eq!(w, 1200);
        let mid = h as f32 / 2.;
        c.bar.app = true;
        assert_eq!(c.bar.hit(Size(w, h), 1164., mid as f64 - 19.), Some(Mute));
        assert_eq!(
            c.bar.hit(Size(w, h), 1164., mid as f64 - 95.),
            Some(Refocus)
        );
        d.present(Some((c.bar, c.keyboard, c.blocked)))?;
        c.handle(
            &d,
            &tx,
            SDL_Event {
                r#type: SDL_EVENT_WINDOW_FOCUS_GAINED.0,
            },
        )?;
        // Focus changes alone must never activate a Mac app.
        expect("")?;
        let quit = SDL_Event {
            key: SDL_KeyboardEvent {
                r#type: SDL_EVENT_KEY_DOWN,
                key: SDLK_Q,
                r#mod: SDL_KMOD_LGUI,
                down: true,
                ..Default::default()
            },
        };
        assert!(matches!(c.handle(&d, &tx, quit)?.action, Some(Disconnect)));
        // Exercise the whole SDL-to-wire path with compositor-only Ctrl.
        // Transfers are disabled here so V is a key, never a clipboard read.
        assert!(!tx.transfers());
        c.omarchy = true;
        for (key, code) in [(SDLK_A, 0), (SDLK_C, 8), (SDLK_X, 7), (SDLK_V, 9)] {
            for down in [true, false] {
                let event = SDL_Event {
                    key: SDL_KeyboardEvent {
                        r#type: if down {
                            SDL_EVENT_KEY_DOWN
                        } else {
                            SDL_EVENT_KEY_UP
                        },
                        key,
                        down,
                        r#mod: SDL_KMOD_CTRL,
                        ..Default::default()
                    },
                };
                c.handle(&d, &tx, event)?;
                let expected = format!("I 1 K {code} {} 0 8\n", u8::from(down));
                expect(&expected)?;
            }
        }
        c.bar.app = false;
        let e = SDL_Event {
            key: SDL_KeyboardEvent {
                r#type: SDL_EVENT_KEY_DOWN,
                key: SDLK_C,
                r#mod: SDL_KMOD_LGUI,
                down: true,
                ..Default::default()
            },
        };
        c.handle(&d, &tx, e)?;
        expect("I 1 K 8 1 0 8")?;
        // Check the actual wire events for both logical and on-screen T/Y.
        for key in [SDLK_T, SDLK_Y] {
            for down in [true, false] {
                let e = SDL_Event {
                    key: SDL_KeyboardEvent {
                        r#type: if down {
                            SDL_EVENT_KEY_DOWN
                        } else {
                            SDL_EVENT_KEY_UP
                        },
                        key,
                        down,
                        ..Default::default()
                    },
                };
                c.handle(&d, &tx, e)?;
            }
        }
        let ty = "I 1 K 17 1 0 0\nI 1 K 17 0 0 0\nI 1 K 16 1 0 0\nI 1 K 16 0 0 0\n";
        expect(ty)?;
        assert!(!c.keyboard.open);
        click(&mut c, &d, &tx, 1164., mid + 19., 1164.);
        assert!(c.keyboard.open);
        click(&mut c, &d, &tx, 525., 172., 525.);
        click(&mut c, &d, &tx, 575., 172., 575.);
        expect(ty)?;
        d.present(Some((c.bar, c.keyboard, c.blocked)))?;
        click(&mut c, &d, &tx, 910., 222., 750.);
        click(&mut c, &d, &tx, 500., 75., 500.);
        click(&mut c, &d, &tx, 260., 272., 260.);
        click(&mut c, &d, &tx, 340., 222., 340.);
        click(&mut c, &d, &tx, 340., 222., 340.);
        let expected = "I 1 K 0 1 0 1\nI 1 K 0 0 0 1\nI 1 K 0 1 0 0\nI 1 K 0 0 0 0\n";
        expect(expected)?;
        click(&mut c, &d, &tx, 850., 77., 850.);
        assert!(c.keyboard.bottom);
        click(&mut c, &d, &tx, 955., h as f32 - 305., 955.);
        assert!(!c.keyboard.open);
        click(&mut c, &d, &tx, 1164., mid + 57., 1164.);
        assert!(!c.bar.expanded);
        d.present(Some((c.bar, c.keyboard, c.blocked)))?;
        click(&mut c, &d, &tx, 1190., mid, 1190.);
        assert!(c.bar.expanded);
        for action in [Mute, Fullscreen, Disconnect, KeyboardToggle] {
            c.bar.hover = Some(action);
            d.present(Some((c.bar, c.keyboard, c.blocked)))?;
        }
        expect("")?;
        assert!(c.set_blocked(Some(BlockedKind::SameApp)));
        d.present(Some((c.bar, c.keyboard, c.blocked)))?;
        let crate::viewer::keys::Rect(bx, by, _, _) = BlockedBanner::bounds(Size(w, h));
        click(&mut c, &d, &tx, (bx + 80.) as f32, (by + 48.) as f32, (bx + 80.) as f32);
        expect("I 1 F")?;
        click(&mut c, &d, &tx, (bx + 210.) as f32, (by + 48.) as f32, (bx + 210.) as f32);
        expect("I 1 G")?;
        click(&mut c, &d, &tx, (bx + 340.) as f32, (by + 48.) as f32, (bx + 340.) as f32);
        assert!(c.blocked.is_none());
        expect("")?;
        assert!(d.pointer(600., mid, false).is_some());
        check_focus_toggle(&mut expect, &tx)?;
        d.capture_choice.set(Some(false));
        d.toggle()?;
        c.dispatch(&d, &tx, None)?;
        assert!(c.bar.full && c.grab == Some(true));
        c.allowed = false;
        c.dispatch(&d, &tx, None)?;
        assert_eq!(c.grab, Some(false));
        d.toggle()?;
        let restored = SDL_Event {
            r#type: SDL_EVENT_WINDOW_RESTORED.0,
        };
        assert!(c.dispatch(&d, &tx, Some(restored))?.resized);
        assert!(!c.bar.full);
        let mut audio = Audio::open("test", false, None)?;
        assert_eq!(audio.metrics(), (0, 0));
        audio.play(&[0xf8, 0xff, 0xfe]);
        assert!(audio.toggle());
        assert!(!audio.toggle());
        let stream = Stream::new(Some(audio));
        assert_eq!(stream.toggle_audio(), Some(true));
        use crate::protocol::wire::{END, Header};
        stream.run(
            &Header {
                kind: END,
                ..Default::default()
            }
            .bytes()[..],
            &tx,
        );
        assert!(stream.take().closed);
        peer.write_all(b"\x00\x00\x08\x00abc")?;
        thread::scope(|scope| {
            let worker = scope.spawn(|| stream.run(BufReader::new(&socket), &tx));
            socket.shutdown(Shutdown::Both).unwrap();
            assert_eq!(worker.join().unwrap().decoded, 0);
        });
        assert!(stream.take().error.is_some());
        drop(stream);
        assert_eq!(unsafe { SDL_WasInit(SDL_INIT_AUDIO) }.0, 0);
        Ok(())
    }

    #[test]
    fn unlock_pointer_forwards_clicks_drags_and_releases_on_focus_loss() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "frostlight-unlock-ptr-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let sock = dir.join("unlock.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock)?;

        let mut ptr = UnlockPointer::with_path(sock.clone());
        // Hover (no button held) does not use the unlock channel.
        assert!(!ptr.drag(100, 200));
        // Releasing an unpressed button falls back to QUIC.
        assert!(!ptr.button(1, false, 100, 200));

        assert!(ptr.button(1, true, 1000, 2000));
        let (peer, _) = listener.accept()?;
        peer.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut lines = BufReader::new(peer).lines();
        assert_eq!(lines.next().unwrap()?, "P 0 1000 2000");
        assert_eq!(lines.next().unwrap()?, "P 1 1000 2000");

        assert!(ptr.drag(1500, 2500));
        assert_eq!(lines.next().unwrap()?, "P 1 1500 2500");

        assert!(ptr.button(1, false, 1500, 2500));
        assert_eq!(lines.next().unwrap()?, "P 0 1500 2500");

        // Right-click uses RFB button mask 4; release_all clears held buttons.
        assert!(ptr.button(3, true, 3000, 4000));
        assert_eq!(lines.next().unwrap()?, "P 0 3000 4000");
        assert_eq!(lines.next().unwrap()?, "P 4 3000 4000");
        ptr.release_all();
        assert_eq!(lines.next().unwrap()?, "P 0 3000 4000");

        drop(ptr);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
