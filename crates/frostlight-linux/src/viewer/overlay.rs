use super::keys::{self, Keyboard, Rect};
use crate::protocol::Size;
use anyhow::Result;
use cairo::{Context, FontSlant, FontWeight, Format, ImageSurface, LineCap, LineJoin};
use std::f64::consts::{FRAC_PI_2 as HALF, PI};
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockedKind {
    SameApp,
    OtherApp,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BlockedAction {
    Focus,
    Admit,
    Dismiss,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BlockedBanner {
    pub kind: BlockedKind,
    pub hover: Option<BlockedAction>,
}
const BANNER_W: i32 = 420;
const BANNER_H: i32 = 76;

impl BlockedBanner {
    pub fn bounds(Size(w, _): Size) -> Rect {
        Rect(
            (w - BANNER_W) as f64 / 2.,
            10.,
            BANNER_W as f64,
            BANNER_H as f64,
        )
    }
    fn buttons(&self) -> &'static [(BlockedAction, &'static str, Rect)] {
        match self.kind {
            BlockedKind::SameApp => &[
                (BlockedAction::Focus, "Bring forward", Rect(22., 38., 124., 22.)),
                (BlockedAction::Admit, "Show window", Rect(154., 38., 124., 22.)),
                (BlockedAction::Dismiss, "Dismiss", Rect(286., 38., 112., 22.)),
            ],
            BlockedKind::OtherApp => &[
                (BlockedAction::Focus, "Bring forward", Rect(76., 38., 136., 22.)),
                (BlockedAction::Dismiss, "Dismiss", Rect(220., 38., 124., 22.)),
            ],
        }
    }
    fn local(size: Size, x: f64, y: f64) -> (f64, f64) {
        let Rect(bx, by, _, _) = Self::bounds(size);
        (x - bx, y - by)
    }
    pub fn contains(&self, size: Size, x: f64, y: f64) -> bool {
        let (lx, ly) = Self::local(size, x, y);
        (6.0..=414.0).contains(&lx) && (4.0..=68.0).contains(&ly)
    }
    pub fn hit(&self, size: Size, x: f64, y: f64) -> Option<BlockedAction> {
        let (lx, ly) = Self::local(size, x, y);
        self.buttons().iter().find_map(|&(action, _, Rect(rx, ry, rw, rh))| {
            ((rx..=rx + rw).contains(&lx) && (ry..=ry + rh).contains(&ly)).then_some(action)
        })
    }
}

pub fn blocked(banner: BlockedBanner) -> Result<ImageSurface> {
    let (surface, c) = canvas(BANNER_W, BANNER_H)?;
    panel(&c, Rect(6., 4., 408., 64.), 14.)?;
    let title = match banner.kind {
        BlockedKind::SameApp => "Another window in this app is blocking input",
        BlockedKind::OtherApp => "Another Mac window is blocking input",
    };
    c.set_source_rgb(0.95, 0.96, 1.);
    legend(&c, title, 210., 22., 13.5)?;
    for &(action, label, rect) in banner.buttons() {
        let hovered = banner.hover == Some(action);
        match action {
            BlockedAction::Focus => {
                c.set_source_rgba(0.24, 0.50, 0.88, if hovered { 0.55 } else { 0.36 });
            }
            BlockedAction::Admit => {
                c.set_source_rgba(1., 1., 1., if hovered { 0.24 } else { 0.14 });
            }
            BlockedAction::Dismiss => {
                c.set_source_rgba(1., 1., 1., if hovered { 0.18 } else { 0.08 });
            }
        }
        rounded(&c, rect, 6.);
        c.fill()?;
        c.set_source_rgb(0.95, 0.97, 1.);
        legend(
            &c,
            label,
            rect.0 + rect.2 / 2.,
            rect.1 + rect.3 / 2.,
            12.,
        )?;
    }
    Ok(surface)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Fullscreen,
    Refocus,
    Mute,
    KeyboardToggle,
    Fold,
    Disconnect,
}
use Action::*;
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    pub app: bool,
    pub expanded: bool,
    pub muted: bool,
    pub keyboard: bool,
    pub full: bool,
    pub toggle: bool,
    pub capture: bool,
    pub hover: Option<Action>,
}
const ROW: f64 = 38.;
const PADDING: f64 = 5.;
const WIDTH: i32 = 256;
const HEIGHT: i32 = 266;
const ACTIONS: &[Action] = &[Refocus, Fullscreen, Mute, KeyboardToggle, Fold, Disconnect];

impl Bar {
    pub fn bounds(Size(w, h): Size) -> Rect {
        Rect(
            (w - WIDTH) as f64,
            (h - HEIGHT) as f64 / 2.,
            WIDTH as f64,
            HEIGHT as f64,
        )
    }
    fn actions(&self) -> &'static [Action] {
        if self.toggle { ACTIONS } else { &ACTIONS[1..] }
    }
    fn half_height(&self) -> f64 {
        self.actions().len() as f64 * ROW / 2. + PADDING
    }
    pub fn hit(&self, Size(w, h): Size, x: f64, y: f64) -> Option<Action> {
        let dy = y - h as f64 / 2.;
        let dx = w as f64 - x;
        if !self.expanded {
            return ((0.0..=24.).contains(&dx) && dy.abs() <= 24.).then_some(Fold);
        }
        let half = self.half_height();
        if (dx - 36.).abs() > 24. || dy.abs() > half {
            return None;
        }
        let row = ((dy + half - PADDING) / ROW) as usize;
        let actions = self.actions();
        Some(actions[row.min(actions.len() - 1)])
    }

    fn tooltip(&self, action: Action) -> (&'static str, &'static str) {
        match action {
            Refocus => (
                "Focus on Mac",
                match (self.full, self.capture) {
                    (true, true) => "On in fullscreen",
                    (true, false) => "Off · click to retry",
                    (_, true) => "On · click for off",
                    (_, false) => "Off · click for on",
                },
            ),
            Fullscreen => (
                if self.full {
                    "Exit fullscreen"
                } else {
                    "Enter fullscreen"
                },
                "Ctrl + Shift + Enter",
            ),
            Mute => (
                if self.muted {
                    "Unmute audio"
                } else {
                    "Mute audio"
                },
                "Ctrl + Shift + M",
            ),
            KeyboardToggle => (
                if self.keyboard {
                    "Hide keyboard"
                } else {
                    "Show keyboard"
                },
                "",
            ),
            Disconnect => ("Disconnect", "Ctrl + Shift + Esc"),
            Fold => ("", ""),
        }
    }
}
pub(super) fn canvas(w: i32, h: i32) -> Result<(ImageSurface, Context)> {
    let surface = ImageSurface::create(Format::ARgb32, w * 2, h * 2)?;
    let c = Context::new(&surface)?;
    c.scale(2., 2.);
    c.set_line_join(LineJoin::Round);
    c.set_line_cap(LineCap::Round);
    c.select_font_face("sans", FontSlant::Normal, FontWeight::Normal);
    Ok((surface, c))
}
pub(super) fn rounded(c: &Context, Rect(x, y, w, h): Rect, r: f64) {
    c.new_sub_path();
    c.arc(x + w - r, y + r, r, -HALF, 0.);
    c.arc(x + w - r, y + h - r, r, 0., HALF);
    c.arc(x + r, y + h - r, r, HALF, PI);
    c.arc(x + r, y + r, r, PI, PI + HALF);
    c.close_path()
}
fn panel(c: &Context, b: Rect, r: f64) -> Result<()> {
    let Rect(x, y, w, h) = b;
    for i in 1..=6 {
        let d = i as f64;
        rounded(c, Rect(x - d, y + 2. - d, w + 2. * d, h + 2. * d), r + d);
        c.set_source_rgba(0., 0., 0., 0.035);
        c.fill()?;
    }
    rounded(c, b, r);
    c.set_source_rgba(0.075, 0.085, 0.115, 0.96);
    c.fill_preserve()?;
    c.set_line_width(1.);
    c.set_source_rgba(1., 1., 1., 0.2);
    c.stroke()?;
    Ok(())
}
fn legend(c: &Context, s: &str, x: f64, y: f64, size: f64) -> Result<()> {
    c.set_font_size(size);
    let e = c.text_extents(s)?;
    c.move_to(
        x - e.width() / 2. - e.x_bearing(),
        y - e.height() / 2. - e.y_bearing(),
    );
    c.show_text(s)?;
    Ok(())
}
pub const NOTICE_SIZE: (i32, i32) = (308, 84);

pub fn reconnecting(notice: &'static str) -> Result<ImageSurface> {
    let (surface, c) = canvas(NOTICE_SIZE.0, NOTICE_SIZE.1)?;
    panel(&c, Rect(7., 6., 294., 68.), 16.)?;
    c.set_source_rgb(0.94, 0.95, 1.);
    legend(&c, notice, 154., 29., 16.)?;
    c.set_source_rgb(0.70, 0.76, 0.86);
    legend(&c, "Ctrl + Shift + Esc to disconnect", 154., 52., 13.)?;
    Ok(surface)
}
pub fn keyboard(k: Keyboard) -> Result<ImageSurface> {
    let (s, c) = canvas(780, 310)?;
    rounded(&c, Rect(0., 0., 780., 310.), 18.);
    c.set_source_rgb(0.085, 0.095, 0.125);
    c.fill()?;
    c.set_source_rgb(0.81, 0.85, 0.93);
    legend(&c, "US keyboard", 70., 25., 15.)?;
    for key in keys::layout() {
        let hover = k.hover == Some(key.cap);
        let text = if k.shifted(key.cap) {
            &key.shifted
        } else {
            &key.normal
        };
        let Rect(x, y, w, h) = key.rect;
        let single = text.chars().count() == 1;
        if k.active(key.cap) || (hover && k.pressed == k.hover) {
            c.set_source_rgb(0.20, 0.45, 0.78)
        } else if hover {
            c.set_source_rgb(0.35, 0.39, 0.47)
        } else if single {
            c.set_source_rgb(0.25, 0.27, 0.32)
        } else {
            c.set_source_rgb(0.18, 0.20, 0.25)
        }
        rounded(&c, key.rect, 8.);
        c.fill()?;
        c.set_source_rgb(0.96, 0.97, 1.);
        let (x, y) = (x + w / 2., y + h / 2.);
        let angle = match text.as_str() {
            "↑" => -HALF,
            "↓" => HALF,
            "←" => PI,
            "→" => 0.,
            _ => {
                legend(&c, text, x, y, if single { 19. } else { 14. })?;
                continue;
            }
        };
        c.save()?;
        c.translate(x, y);
        c.rotate(angle);
        c.set_line_width(1.8);
        c.move_to(-7., 0.);
        c.line_to(7., 0.);
        c.move_to(1., -6.);
        c.line_to(7., 0.);
        c.line_to(1., 6.);
        c.stroke()?;
        c.restore()?;
    }
    Ok(s)
}
pub fn toolbar(bar: Bar) -> Result<ImageSurface> {
    let (surface, c) = canvas(WIDTH, HEIGHT)?;
    c.translate(WIDTH as f64 - 36., HEIGHT as f64 / 2.);
    if !bar.expanded {
        c.translate(24., 0.);
        panel(&c, Rect(-12., -24., 40., 48.), 14.)?;
        c.scale(-1., 1.);
        icon(&c, bar, Fold)?;
        return Ok(surface);
    }
    let half = bar.half_height();
    panel(&c, Rect(-24., -half, 48., 2. * half), 24.)?;
    c.translate(0., -half + PADDING + ROW / 2.);
    for &action in bar.actions() {
        c.save()?;
        if action != Disconnect {
            c.set_source_rgba(1., 1., 1., 0.15);
            c.rectangle(-12., ROW / 2. - 0.5, 24., 1.);
            c.fill()?;
        }
        if bar.hover == Some(action) && action != Fold {
            tooltip(&c, bar, action)?;
        }
        if action == Refocus && bar.capture {
            c.new_path();
            c.arc(0., 0., 17., 0., 2. * PI);
            c.set_source_rgb(0.16, 0.42, 0.80);
            c.fill()?;
        }
        icon(&c, bar, action)?;
        c.restore()?;
        c.translate(0., ROW);
    }
    Ok(surface)
}

fn tooltip(c: &Context, bar: Bar, action: Action) -> Result<()> {
    let (label, shortcut) = bar.tooltip(action);
    c.arc(0., 0., 18., 0., 2. * PI);
    if action == Disconnect {
        c.set_source_rgba(1., 0.25, 0.28, 0.22)
    } else {
        c.set_source_rgba(1., 1., 1., 0.14)
    }
    c.fill()?;
    panel(c, Rect(-186., -23., 152., 46.), 12.)?;
    c.select_font_face("sans", FontSlant::Normal, FontWeight::Bold);
    c.set_font_size(13.);
    c.set_source_rgb(1., 1., 1.);
    c.move_to(-173., if shortcut.is_empty() { 5. } else { -3. });
    c.show_text(label)?;
    c.select_font_face("sans", FontSlant::Normal, FontWeight::Normal);
    c.set_font_size(11.5);
    c.set_source_rgb(0.73, 0.76, 0.82);
    c.move_to(-173., 13.);
    c.show_text(shortcut)?;
    c.new_path();
    Ok(())
}

fn icon(c: &Context, bar: Bar, action: Action) -> Result<()> {
    c.new_path();
    c.set_line_width(1.9);
    c.set_source_rgb(0.96, 0.97, 1.);
    match action {
        Fullscreen => {
            for _ in 0..4 {
                let n = if bar.full { 3. } else { 8. };
                c.move_to(8., 3.);
                c.line_to(n, n);
                c.line_to(3., 8.);
                c.rotate(HALF);
            }
            c.stroke()?;
        }
        Refocus => {
            rounded(c, Rect(-9., -7., 18., 14.), 2.);
            c.stroke()?;
            c.move_to(-9., -3.);
            c.line_to(9., -3.);
            c.stroke()?;
        }
        Mute => {
            c.move_to(-9., -3.);
            for (x, y) in [(-5., -3.), (0., -7.5), (0., 7.5), (-5., 3.), (-9., 3.)] {
                c.line_to(x, y)
            }
            c.close_path();
            c.stroke()?;
            if bar.muted {
                c.move_to(4., -3.);
                c.line_to(10., 3.);
                c.move_to(10., -3.);
                c.line_to(4., 3.);
            } else {
                for r in [5., 9.] {
                    c.new_sub_path();
                    c.arc(0., 0., r, -0.75, 0.75);
                }
            }
            c.stroke()?;
        }
        KeyboardToggle => {
            if bar.keyboard {
                c.set_source_rgb(0.45, 0.78, 1.)
            }
            rounded(c, Rect(-10., -7., 20., 14.), 3.);
            c.stroke()?;
            for y in [-4., 0.] {
                for x in [-6., -2., 2., 6.] {
                    c.rectangle(x - 1., y, 2., 2.);
                }
            }
            c.rectangle(-5., 3., 10., 1.5);
            c.fill()?;
        }
        Disconnect => {
            c.set_source_rgb(1., 0.45, 0.45);
            c.new_sub_path();
            c.arc(0., 0., 8., -0.87, PI + 0.87);
            c.move_to(0., -9.);
            c.line_to(0., -1.);
            c.stroke()?;
        }
        Fold => {
            if bar.capture && !bar.expanded {
                c.set_source_rgb(0.45, 0.78, 1.)
            } else if bar.hover == Some(Fold) {
                c.set_source_rgb(1., 1., 1.)
            } else {
                c.set_source_rgb(0.74, 0.79, 0.88)
            }
            c.set_line_width(2.);
            c.move_to(-2.5, -5.);
            c.line_to(2.5, 0.);
            c.line_to(-2.5, 5.);
            c.stroke()?;
        }
    }
    Ok(())
}

#[test]
fn toolbar_rows() {
    let size = Size(1200, 800);
    for app in [false, true] {
        let bar = Bar {
            app,
            expanded: true,
            muted: false,
            keyboard: false,
            full: false,
            toggle: app,
            capture: false,
            hover: None,
        };
        let top = if app { 281 } else { 300 };
        let rows = if app { ACTIONS } else { &ACTIONS[1..] };
        for y in 0..800 {
            let expected = if (top..=800 - top).contains(&y) {
                let row = ((y - top - 5) / 38) as usize;
                Some(rows[row.min(rows.len() - 1)])
            } else {
                None
            };
            assert_eq!(bar.hit(size, 1164., y as f64), expected);
        }
    }
}

#[test]
fn focus_toggle_renders_its_state() {
    let pixels = |bar: Bar| {
        let mut s = toolbar(bar).unwrap();
        s.data().unwrap().to_vec()
    };
    for app in [false, true] {
        for expanded in [false, true] {
            let off = Bar {
                app,
                expanded,
                muted: false,
                keyboard: false,
                full: false,
                toggle: true,
                capture: false,
                hover: None,
            };
            let on = Bar {
                capture: true,
                ..off
            };
            assert_ne!(pixels(off), pixels(on));
            assert_eq!(off.tooltip(Refocus), ("Focus on Mac", "Off · click for on"));
            assert_eq!(on.tooltip(Refocus), ("Focus on Mac", "On · click for off"));
            let full = Bar { full: true, ..on };
            assert_eq!(full.tooltip(Refocus).1, "On in fullscreen");
        }
    }
}

#[test]
fn blocked_banner_hits_and_renders() {
    let size = Size(1200, 800);
    let Rect(bx, by, _, _) = BlockedBanner::bounds(size);
    let same = BlockedBanner {
        kind: BlockedKind::SameApp,
        hover: None,
    };
    assert!(same.contains(size, bx + 50., by + 20.));
    assert!(!same.contains(size, bx - 5., by + 20.));
    assert_eq!(same.hit(size, bx + 80., by + 48.), Some(BlockedAction::Focus));
    assert_eq!(same.hit(size, bx + 210., by + 48.), Some(BlockedAction::Admit));
    assert_eq!(
        same.hit(size, bx + 340., by + 48.),
        Some(BlockedAction::Dismiss)
    );
    let other = BlockedBanner {
        kind: BlockedKind::OtherApp,
        hover: Some(BlockedAction::Focus),
    };
    assert_eq!(
        other.hit(size, bx + 140., by + 48.),
        Some(BlockedAction::Focus)
    );
    assert_eq!(
        other.hit(size, bx + 280., by + 48.),
        Some(BlockedAction::Dismiss)
    );
    let s1 = blocked(same).unwrap();
    let s2 = blocked(other).unwrap();
    assert_eq!((s1.width(), s1.height()), (s2.width(), s2.height()));
}
