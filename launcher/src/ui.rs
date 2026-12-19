#[cfg(apple_session)]
pub(super) mod password;
use super::*;
use std::fs;
#[derive(Clone, Copy)]
pub struct Theme {
    bg: u32,
    fg: u32,
    sub: u32,
    line: u32,
    accent: u32,
    selected: u32,
    green: u32,
    well: u32,
}
impl Theme {
    pub fn load() -> Self {
        let raw = fs::read_to_string(
            settings::home().join(".local/state/omarchy/current/theme/colors.toml"),
        )
        .unwrap_or_default();
        let color = |key: &str, default| {
            raw.lines()
                .filter_map(|l| l.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .and_then(|(_, v)| {
                    u32::from_str_radix(v.trim().trim_matches('"').trim_start_matches('#'), 16).ok()
                })
                .unwrap_or(default)
        };
        Self {
            bg: color("background", 0x1a1b26),
            fg: color("bright_foreground", 0xc0caf5),
            sub: color("foreground", 0xa9b1d6),
            line: color("muted", 0x414868),
            accent: color("accent", 0x7aa2f7),
            selected: color("selection", 0x292e42),
            green: color("green", 0x9ece6a),
            well: color("dark_background", 0x13141c),
        }
    }
}
fn symbol(path: &str, color: u32, size: f32) -> impl IntoElement {
    // GPUI 0.2 rasterizes SVGs in RGBA while its polychrome atlas reads BGRA.
    let color = (color & 0xff00) | ((color & 255) << 16) | (color >> 16);
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 24 24"><path d="{path}" fill="none" stroke="#{color:06x}" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/></svg>"##
    );
    img(Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        svg.into_bytes(),
    )))
    .size(px(size))
    .flex_none()
}
const SEARCH: &str = "M17 10.5a6.5 6.5 0 1 1-13 0a6.5 6.5 0 0 1 13 0M15 15l6 6";
const DISPLAY: &str = "M3 4h18v13H3zM12 17v4M8 21h8";
const STAR: &str = "M12 2l3.1 6.3L22 9.4l-5 4.8 1.2 6.8-6.2-3.2L5.8 21 7 14.2 2 9.4l6.9-1.1z";
const LINK: &str = "M3 18l6-6-6-6M10 18l6-6-6-6M17 18l5-6-5-6";
const SLIDERS: &str =
    "M3 7h5m4 0h9M3 17h9m4 0h5M12 7a2 2 0 1 1-4 0 2 2 0 1 1 4 0M16 17a2 2 0 1 1-4 0 2 2 0 1 1 4 0";
const SIGNAL: &str = "M4 19v-3m5 3v-7m5 7V8m5 11V4";
const ADD: &str = "M4 12h16M12 4v16";
const CHECK: &str = "M4 12l5 5L20 6";
const CLOSE: &str = "M6 6l12 12M6 18L18 6";
const REFRESH: &str = "M21 10a9 9 0 1 0-2 8M21 4v6h-6";
fn line() -> Div {
    div().flex().items_center()
}
fn col() -> Div {
    div().flex().flex_col()
}
fn text(s: impl Into<SharedString>, color: u32, size: f32) -> Div {
    div()
        .text_size(px(size))
        .text_color(rgb(color))
        .truncate()
        .child(s.into())
}
fn hint(k: &str, label: &str, t: Theme) -> Div {
    line()
        .gap(px(6.))
        .child(
            text(k.to_string(), t.fg, 12.)
                .bg(rgb(t.selected))
                .rounded(px(4.))
                .px(px(6.))
                .py(px(2.)),
        )
        .child(text(label.to_string(), t.sub, 12.))
}
pub fn stats(id: &str) -> String {
    let mut sessions = 0;
    let mut fps = 0.;
    let mut mbps = 0.;
    if let Some(dir) = settings::runtime_dir()
        .ok()
        .and_then(|p| fs::read_dir(p.join("frostlight").join(id)).ok())
    {
        for item in dir.flatten() {
            let path = item.path();
            if path.extension().is_none_or(|x| x != "stats")
                || item
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_none_or(|age| age.as_secs() > 3)
            {
                continue;
            }
            if let Ok(s) = fs::read_to_string(path)
                && let Some((a, b)) = s.split_once(' ')
                && let (Ok(a), Ok(b)) = (a.parse::<f64>(), b.parse::<f64>())
            {
                sessions += 1;
                fps += a;
                mbps += b;
            }
        }
    }
    if sessions == 0 {
        "None".into()
    } else {
        format!(
            "{sessions}  ·  {:.0} fps avg  ·  {mbps:.1} Mbps",
            fps / sessions as f64
        )
    }
}
impl Palette {
    fn detail(&self, r: &Row, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let mut pane = col()
            .w(px(292.))
            .flex_none()
            .h_full()
            .border_l_1()
            .border_color(rgb(t.line))
            .items_center()
            .justify_center()
            .px(px(18.))
            .gap(px(10.));
        let m = self.saved.machines.get(r.machine);
        let state = m.and_then(|m| self.states.get(&m.id));
        let app = state.and_then(|s| s.catalog.apps.get(&r.bundle));
        let thumb = self.preview.as_ref().filter(|(id, _)| {
            m.is_some_and(|m| self.previews_enabled(m)) && r.key(&self.saved).as_ref() == Some(id)
        });
        if let Some((_, Some(image))) = thumb {
            pane = pane.child(
                img(image.clone())
                    .w(px(252.))
                    .h(px(144.))
                    .object_fit(ObjectFit::Contain),
            );
        } else if let Some(icon) = app.and_then(|a| a.icon.as_ref()) {
            pane = pane.child(img(icon.clone()).size(px(78.)));
        } else {
            pane = pane.child(symbol(
                match self.tab {
                    Tab::Settings => SLIDERS,
                    Tab::Machines => SIGNAL,
                    _ => DISPLAY,
                },
                t.accent,
                54.,
            ));
        }
        let name = if matches!(r.action, RowAction::Manage(_))
            && !matches!(self.editor, Editor::Edit(..))
            && !matches!(r.action, RowAction::Manage(Manage::Add))
        {
            &m.unwrap().host
        } else if let Some(app) = app {
            &app.name
        } else {
            &r.name
        };
        pane = pane.child(
            text(name.clone(), t.fg, 17.)
                .font_weight(FontWeight::SEMIBOLD)
                .max_w_full(),
        );
        let desc = match r.action {
            RowAction::Setting { help, .. } => help.to_string(),
            RowAction::Desktop { .. } => r.detail.clone(),

            RowAction::Manage(Manage::Add | Manage::Save | Manage::Alias) => "Enter a hostname or user@host, or choose an SSH alias. First connect in a terminal to verify the host key. frostlight uses your SSH keys or agent.".into(),
            RowAction::Manage(Manage::Confirm | Manage::Cancel) if matches!(self.editor, Editor::Remove(_)) => "Remove this Mac, its settings and its frostlight launcher entries?".into(),
            RowAction::Manage(_) => {
                let state = state.unwrap();
                format!("{}\n\nActive streams · {}", state.status, state.stats)
            }
            _ if matches!(thumb, Some((_, None))) => {
                "Preview unavailable".into()
            }
            _ => r
                .window
                .as_ref()
                .map(|w| w.title.clone())
                .unwrap_or_else(|| "Launch on Mac".into()),
        };
        if let Some(m) = m.filter(|_| r.action.can_pin()) {
            let pinned = if r.action.main_display() {
                desktop_pin::pinned(&settings::data(), m)
            } else {
                remote::is_pinned(&settings::data(), m, m.id == self.saved.default, &r.bundle)
            };
            pane = pane.child(text(desc, t.sub, 13.).max_w_full()).child(
                line()
                    .gap(px(8.))
                    .mt(px(4.))
                    .child(
                        line()
                            .id("pin")
                            .cursor_pointer()
                            .rounded(px(7.))
                            .px(px(12.))
                            .h(px(34.))
                            .gap(px(7.))
                            .bg(rgb(t.selected))
                            .hover(move |s| s.bg(rgb(t.line)))
                            .on_click(cx.listener(|s, _, _, cx| s.pin(cx)))
                            .child(symbol(if pinned { CHECK } else { ADD }, t.accent, 16.))
                            .child(text(
                                if pinned {
                                    "Remove from launcher"
                                } else {
                                    "Add to launcher"
                                },
                                t.fg,
                                13.,
                            )),
                    )
                    .when(matches!(r.action, RowAction::App { .. }), |d| {
                        d.child(
                            line()
                                .id("star")
                                .cursor_pointer()
                                .rounded(px(7.))
                                .px(px(9.))
                                .h(px(34.))
                                .bg(rgb(t.selected))
                                .hover(move |s| s.bg(rgb(t.line)))
                                .on_click(cx.listener(|s, _, _, cx| s.favorite(cx)))
                                .child(symbol(
                                    STAR,
                                    if m.settings.favorites.contains(&r.bundle) {
                                        t.accent
                                    } else {
                                        t.sub
                                    },
                                    16.,
                                )),
                        )
                    }),
            );
        } else {
            pane = pane.child(
                div()
                    .text_center()
                    .text_size(px(14.))
                    .text_color(rgb(t.sub))
                    .child(desc),
            );
        }
        let label = match r.action {
            RowAction::App { multiple: true } => "Choose window",
            RowAction::App { .. } | RowAction::Window => "Open",
            RowAction::Manage(Manage::Select) => "Manage",
            RowAction::Manage(Manage::Alias) => "Use alias",
            RowAction::Manage(_) => &r.name,
            RowAction::Setting { .. } => "Change",
            RowAction::Desktop { .. } => "Connect",
        };
        pane.child(
            line()
                .id("go")
                .when(app.is_some(), |d| d.px(px(18.)).h(px(34.)).rounded(px(7.)))
                .when(app.is_none(), |d| {
                    d.mt(px(10.)).px(px(16.)).py(px(7.)).rounded(px(6.))
                })
                .bg(rgb(t.accent))
                .cursor_pointer()
                .hover(|s| s.opacity(0.85))
                .on_click(cx.listener(|s, _, _, cx| s.activate(cx)))
                .child(text(label.to_owned(), t.well, 14.).font_weight(FontWeight::SEMIBOLD)),
        )
    }
}
impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let rows = self.rows();
        let online = self.states.values().any(|s| s.online);
        let loading = self.states.values().any(|s| s.loading);
        let current = rows
            .get(self.selection)
            .and_then(|r| self.saved.machines.get(r.machine));
        let selected = current.and_then(|m| self.states.get(&m.id));
        let mut tabs = line()
            .px(px(18.))
            .h(px(42.))
            .gap(px(19.))
            .border_b_1()
            .border_color(rgb(t.line))
            .flex_none();
        for (tab, name) in TABS {
            let selected = tab == self.tab;
            tabs = tabs.child(
                line()
                    .id(name)
                    .cursor_pointer()
                    .h_full()
                    .border_b_2()
                    .border_color(rgb(if selected { t.accent } else { t.bg }))
                    .on_click(cx.listener(move |s, _, _, cx| s.switch(tab, cx)))
                    .child(
                        text(name, if selected { t.accent } else { t.sub }, 14.)
                            .font_weight(FontWeight::MEDIUM)
                            .hover(move |s| s.text_color(rgb(t.fg))),
                    ),
            );
        }
        tabs = tabs
            .child(div().flex_1())
            .child(text(
                if rows.is_empty() {
                    String::new()
                } else {
                    format!("{} / {}", self.selection + 1, rows.len())
                },
                t.sub,
                12.,
            ))
            .child(
                line()
                    .id("refresh")
                    .cursor_pointer()
                    .on_click(cx.listener(|s, _, _, cx| s.refresh(None, cx)))
                    .child(symbol(REFRESH, t.sub, 16.)),
            );
        let mut list = col().flex_1().min_w_0().p(px(8.)).gap(px(2.));
        for (i, r) in rows.iter().enumerate().skip(self.offset).take(ROWS) {
            let active = self.selection == i;
            let m = self.saved.machines.get(r.machine);
            let state = m.and_then(|m| self.states.get(&m.id));
            let app = state.and_then(|s| s.catalog.apps.get(&r.bundle));
            let mut row = line()
                .id(("row", i))
                .h(px(52.))
                .rounded(px(7.))
                .px(px(12.))
                .gap(px(11.))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(t.selected)))
                .when(!active, |d| d.hover(move |s| s.bg(rgb(t.well))))
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.scroll = Default::default();
                    s.select(i, cx);
                    if active || !matches!(s.tab, Tab::Apps | Tab::Windows) {
                        s.activate(cx);
                    }
                }));
            if let Some(icon) = app.and_then(|a| a.icon.as_ref()) {
                row = row.child(img(icon.clone()).size(px(35.)).flex_none());
            } else if self.tab == Tab::Apps && r.action.main_display() {
                row = row.child(symbol(DISPLAY, t.accent, 35.));
            }
            if self.tab == Tab::Windows {
                row = row.child(
                    col()
                        .flex_1()
                        .min_w_0()
                        .child(text(r.name.clone(), t.fg, 14.))
                        .child(text(r.detail.clone(), t.sub, 12.)),
                );
            } else {
                row = row.child(
                    text(r.name.clone(), t.fg, 15.)
                        .font_weight(FontWeight::MEDIUM)
                        .flex_1(),
                );
                if app.is_some() && m.is_some_and(|m| m.settings.favorites.contains(&r.bundle)) {
                    row = row.child(symbol(STAR, t.accent, 14.));
                }
                if app.is_some_and(|a| a.running) {
                    row = row.child(div().rounded_full().size(px(6.)).bg(rgb(t.green)));
                }
                if self.tab != Tab::Desktop {
                    row = row.child(text(
                        r.detail.clone(),
                        if self.tab == Tab::Settings {
                            t.accent
                        } else {
                            t.sub
                        },
                        13.,
                    ));
                }
            }
            list = list.child(row);
        }
        let mut body = line()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, cx| {
                let step = s.scroll.step(e.delta, std::time::Instant::now());
                if step != 0 {
                    s.select(s.selection.saturating_add_signed(step), cx);
                }
            }));
        if let Some(row) = rows.get(self.selection) {
            body = body.child(list.h_full()).child(self.detail(row, cx));
        } else {
            let label = if !self.message.is_empty() {
                self.message.clone()
            } else if loading {
                "Connecting…".into()
            } else if !online {
                "Offline · Check Machines".into()
            } else if self.filter.is_some() && self.query.is_empty() {
                "No windows left for this app. Ctrl+R to refresh or Esc for Apps.".into()
            } else if self.tab == Tab::Windows && self.query.is_empty() {
                "No shareable windows. Open an app first.".into()
            } else {
                "No matches".into()
            };
            body = body.child(
                col()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap(px(14.))
                    .child(symbol(LINK, t.accent, 38.))
                    .child(text(label, t.sub, 15.))
                    .when(!online && !loading, |d| {
                        d.child(
                            line()
                                .id("retry")
                                .cursor_pointer()
                                .on_click(cx.listener(|s, _, _, cx| s.refresh(None, cx)))
                                .child(text("Retry", t.accent, 15.)),
                        )
                    }),
            );
        }
        let prompt = if self.query.is_empty() {
            match self.tab {
                Tab::Apps => "Search Mac apps",
                Tab::Windows => "Search windows",
                Tab::Desktop => "Find a display",
                Tab::Settings => "Find a setting",
                Tab::Machines => match self.editor {
                    Editor::Edit(..) => "SSH hostname or user@host",
                    Editor::List => "Find a Mac",
                    _ => "Manage Mac",
                },
            }
            .into()
        } else {
            self.query.clone()
        };
        let search = line()
            .h(px(60.))
            .flex_none()
            .px(px(19.))
            .gap(px(13.))
            .child(symbol(SEARCH, t.accent, 23.))
            .child(
                text(
                    prompt,
                    if self.query.is_empty() { t.sub } else { t.fg },
                    19.,
                )
                .flex_1(),
            )
            .child(symbol(LINK, t.accent, 19.))
            .child(text("frostlight", t.fg, 15.).font_weight(FontWeight::BOLD))
            .child(div().w(px(1.)).h(px(18.)).bg(rgb(t.line)))
            .child(
                line()
                    .id("close")
                    .cursor_pointer()
                    .on_click(|_, _, cx| cx.quit())
                    .child(symbol(CLOSE, t.sub, 18.)),
            );
        let mut foot = line()
            .px(px(18.))
            .h(px(44.))
            .flex_none()
            .gap(px(13.))
            .border_t_1()
            .border_color(rgb(t.line))
            .bg(rgb(t.well))
            .child(div().size(px(7.)).rounded_full().bg(rgb(
                if selected.map_or(online, |s| s.online) {
                    t.green
                } else {
                    t.sub
                },
            )))
            .child(
                text(
                    if !self.message.is_empty() {
                        self.message.clone()
                    } else if selected.map_or(online, |s| s.online) {
                        current
                            .map(|m| {
                                format!(
                                    "{}   {}",
                                    m.host,
                                    self.states[&m.id].status.split('·').next().unwrap_or("")
                                )
                            })
                            .unwrap_or_default()
                    } else if matches!(self.editor, Editor::Edit(..)) {
                        "SSH · No passwords saved".into()
                    } else if loading {
                        "Connecting…".into()
                    } else {
                        "Offline".into()
                    },
                    t.sub,
                    13.,
                )
                .flex_1(),
            );
        let action = rows.get(self.selection).map(|r| r.action);
        if matches!(action, Some(RowAction::App { .. })) {
            foot = foot.child(hint("Ctrl D", "Favorite", t));
        }
        if action.is_some_and(RowAction::can_pin) {
            foot = foot.child(hint("Ctrl P", "Launcher", t));
        }
        foot = foot.child(hint("Tab", "Switch", t)).child(hint(
            "Enter",
            match action {
                Some(RowAction::Desktop { .. }) => "Connect",
                Some(RowAction::Setting { .. }) => "Change",
                Some(RowAction::Manage(_)) => "Select",
                _ => "Open",
            },
            t,
        ));
        col()
            .size_full()
            .bg(rgb(t.bg))
            .text_color(rgb(t.fg))
            .font_family("Adwaita Sans")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(search)
            .child(tabs)
            .child(body)
            .child(foot)
    }
}
