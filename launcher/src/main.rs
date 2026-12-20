#[path = "../../src/connection.rs"]
mod connection;
mod desktop_pin;
mod machines;
mod remote;
mod rows;
mod scroll;
#[path = "../../src/settings.rs"]
mod settings;
mod ui;

use connection::{LaunchIntent, LaunchTarget};
use gpui::{prelude::*, *};
use machines::{Editor, Manage};
use remote::{Catalog, RemoteWindow};
use rows::{Row, RowAction};
use settings::{Machines, Settings};
use std::{
    collections::HashMap,
    env,
    os::unix::process::CommandExt,
    panic,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Apps,
    Windows,
    Desktop,
    Settings,
    Machines,
}
const TABS: [(Tab, &str); 5] = [
    (Tab::Apps, "Apps"),
    (Tab::Windows, "Windows"),
    (Tab::Desktop, "Desktop"),
    (Tab::Settings, "Settings"),
    (Tab::Machines, "Machines"),
];
const ROWS: usize = 6;

#[derive(Default)]
struct State {
    catalog: Catalog,
    preview_busy: bool,
    status: String,
    online: bool,
    loading: bool,
    stats: String,
    generation: u64,
}
type PreviewKey = (String, u32, i32);
struct Palette {
    focus: FocusHandle,
    tab: Tab,
    query: String,
    selection: usize,
    scroll: scroll::Scroll,
    offset: usize,
    filter: Option<(String, String)>,
    saved: Machines,
    states: HashMap<String, State>,
    editor: Editor,
    scope: Option<String>,
    settings_id: String,
    privacy: Option<bool>,
    preview: Option<(PreviewKey, Option<Arc<RenderImage>>)>,
    theme: ui::Theme,
    message: String,
}
// An app request may open a window. A host CHOOSE reply can only filter a picker.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Apps,
    Windows,
    Open(String),
    Choose(String),
    Machines,
}

struct LaunchArgs {
    action: Action,
    id: String,
    scoped: bool,
    privacy: Option<bool>,
}

const ADD_HELP: &str =
    "Save a trusted SSH destination with frostlight launcher --add-machine HOST.";

impl LaunchArgs {
    fn parse(saved: &Machines, args: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let (selector, mut rest) = settings::machine_args(args)?;
        let mut privacy = None;
        rest.retain(|arg| {
            match arg.as_str() {
                "--private" => privacy = Some(true),
                "--no-private" => privacy = Some(false),
                _ => return true,
            }
            false
        });
        let action = match rest.as_slice() {
            [] => Action::Apps,
            [a] if a == "--windows" => Action::Windows,
            [a] if a == "--machines" => Action::Machines,
            [mode, b] if mode == "--choose" && settings::valid(b) => Action::Choose(b.clone()),
            [b] if settings::valid(b) => Action::Open(b.clone()),
            _ => anyhow::bail!("Invalid launcher arguments. See frostlight launcher --help."),
        };
        let id = if saved.machines.is_empty() && selector.is_none() {
            String::new()
        } else {
            saved.resolve(selector.as_deref())?.id.clone()
        };
        Ok(Self {
            action,
            id,
            scoped: selector.is_some(),
            privacy,
        })
    }

    fn sdl_args(&self, saved: &Machines) -> anyhow::Result<Vec<String>> {
        anyhow::ensure!(!self.id.is_empty(), "No Mac configured. {ADD_HELP}");
        let machine = saved.resolve(Some(&format!("id:{}", self.id)))?;
        let args = match &self.action {
            Action::Machines => anyhow::bail!("The Machines editor requires GPUI. {ADD_HELP}"),
            Action::Open(b) => vec!["remote".into(), b.clone()],
            Action::Choose(b) => vec!["pick".into(), "--choose".into(), b.clone()],
            Action::Apps | Action::Windows => vec!["pick".into()],
        };
        Ok(machine.launch_args(args, self.privacy))
    }
}

impl Palette {
    fn new(saved: Machines, args: LaunchArgs, cx: &mut Context<Self>) -> Self {
        let LaunchArgs {
            action,
            id,
            scoped,
            privacy,
        } = args;
        let (tab, filter) = match action {
            _ if saved.machines.is_empty() => (Tab::Machines, None),
            Action::Apps | Action::Open(_) => (Tab::Apps, None),
            Action::Windows => (Tab::Windows, None),
            Action::Choose(bundle) => (Tab::Windows, Some((id.clone(), bundle))),
            Action::Machines => (Tab::Machines, None),
        };
        let mut s = Self {
            focus: cx.focus_handle(),
            tab,
            query: String::new(),
            selection: 0,
            scroll: Default::default(),
            offset: 0,
            filter,
            states: saved
                .machines
                .iter()
                .map(|m| (m.id.clone(), State::default()))
                .collect(),
            editor: Editor::List,
            scope: (scoped && tab != Tab::Machines).then(|| id.clone()),
            settings_id: id,
            privacy,
            saved,
            preview: None,
            theme: ui::Theme::load(),
            message: String::new(),
        };
        if s.saved.machines.is_empty() {
            s.edit(None)
        }
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(1200)).await;
                if this
                    .update(cx, |s, cx| {
                        s.preview(cx);
                        if s.tab == Tab::Machines {
                            for (id, state) in &mut s.states {
                                state.stats = ui::stats(id)
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        s
    }
    fn refresh(&mut self, mut pending: Option<String>, cx: &mut Context<Self>) {
        self.message.clear();
        for i in 0..self.saved.machines.len() {
            let m = &self.saved.machines[i];
            if self.scope.as_ref().is_some_and(|id| id != &m.id) {
                continue;
            }
            let bundle = pending.take_if(|_| self.settings_id == m.id);
            self.fetch(i, bundle, cx)
        }
        cx.notify()
    }
    fn fetch(&mut self, index: usize, pending: Option<String>, cx: &mut Context<Self>) {
        let mut m = self.saved.machines[index].clone();
        // The manager uses this setting to bypass the metadata cache. Keep
        // the override local to this request, including a CHOOSE handoff.
        m.settings.privacy = self.privacy.unwrap_or(m.settings.privacy);
        let state = self.states.get_mut(&m.id).unwrap();
        if state.loading {
            return;
        }
        state.status = "Connecting…".into();
        state.loading = true;
        state.generation += 1;
        let generation = state.generation;
        cx.spawn(async move |this, cx| {
            let id = m.id.clone();
            let (status, result) = cx
                .background_executor()
                .spawn(async move {
                    match remote::status(&m) {
                        Ok(status) => (Some(status), remote::catalog(&m)),
                        Err(e) => (None, Err(e)),
                    }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                // Re-resolve the stable ID because removals can shift row indices.
                let Some(i) = s.saved.machines.iter().position(|m| m.id == id) else {
                    return;
                };
                let selected = s
                    .selected()
                    .filter(|r| r.machine != i && matches!(s.tab, Tab::Apps | Tab::Windows));
                let state = s.states.get_mut(&id).unwrap();
                if state.generation != generation {
                    return;
                }
                state.loading = false;

                state.online = status.is_some();
                state.status = status.unwrap_or_default();
                match result {
                    Ok(c) => {
                        state.catalog = c;
                        if let Some(bundle) = pending {
                            s.activate_app(i, bundle, cx)
                        }
                    }
                    Err(e) => {
                        state.catalog = Catalog::default();
                        if state.online {
                            state.status.push_str(" · ");
                        }
                        state.status.push_str(&e.to_string());
                        if pending.is_some() || s.saved.machines.len() == 1 {
                            s.message = e.to_string();
                        }
                    }
                }
                let rows = s.rows();
                if let Some(row) = selected
                    && let Some(index) = rows.iter().position(|r| {
                        r.machine == row.machine && r.bundle == row.bundle && r.window == row.window
                    })
                {
                    s.select(index, cx)
                } else if s.selection >= rows.len() {
                    s.reset()
                }
                s.preview(cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn selected(&self) -> Option<Row> {
        self.rows().into_iter().nth(self.selection)
    }
    fn clear_preview(&mut self, cx: &mut Context<Self>) {
        if let Some((_, Some(old))) = self.preview.take() {
            cx.drop_image(old, None)
        }
    }
    fn previews_enabled(&self, machine: &settings::Machine) -> bool {
        machine.settings.previews && !self.privacy.unwrap_or(machine.settings.privacy)
    }
    fn preview(&mut self, cx: &mut Context<Self>) {
        let Some(Row {
            machine,
            window: Some(w),
            ..
        }) = self.selected()
        else {
            return;
        };
        let m = &self.saved.machines[machine];
        if !self.previews_enabled(m) {
            return;
        }
        let state = self.states.get_mut(&m.id).unwrap();
        if state.preview_busy {
            return;
        }
        state.preview_busy = true;
        let generation = state.generation;
        let m = m.clone();
        let key = (m.id.clone(), w.id, w.pid);
        cx.spawn(async move |this, cx| {
            let data = cx
                .background_executor()
                .spawn(async move { remote::preview(&m, &w).ok() })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.states.get_mut(&key.0) else {
                    return;
                };
                state.preview_busy = false;
                let current = state.generation;
                if !s
                    .saved
                    .machines
                    .iter()
                    .any(|m| m.id == key.0 && s.previews_enabled(m))
                    || current != generation
                    || s.selected().and_then(|r| r.key(&s.saved)).as_ref() != Some(&key)
                {
                    return;
                }
                let image = data.and_then(|bytes| {
                    Image::from_bytes(ImageFormat::Png, bytes)
                        .to_image_data(cx.svg_renderer())
                        .ok()
                });
                s.clear_preview(cx);
                s.preview = Some((key, image));
                cx.notify();
            });
        })
        .detach();
    }
    fn reset(&mut self) {
        self.scroll = Default::default();
        self.selection = 0;
        self.offset = 0;
    }
    fn switch(&mut self, t: Tab, cx: &mut Context<Self>) {
        self.query.clear();
        self.filter = None;
        self.tab = t;
        if matches!(t, Tab::Machines | Tab::Settings) && self.scope.take().is_some() {
            self.refresh(None, cx)
        }
        self.reset();
        self.editor = Editor::List;
        self.message.clear();
        if self.saved.machines.is_empty() {
            self.tab = Tab::Machines;
            self.edit(None)
        }
        self.preview(cx);
        cx.notify()
    }
    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        self.selection = i.min(self.rows().len().saturating_sub(1));
        self.offset = self
            .offset
            .min(self.selection)
            .max((self.selection + 1).saturating_sub(ROWS));
        self.preview(cx);
        cx.notify()
    }
    fn connect(
        &mut self,
        i: usize,
        target: LaunchTarget,
        private: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        match self.saved.machines[i].connect(LaunchIntent { target, private }) {
            Ok(()) => cx.quit(),
            Err(e) => self.message = e.to_string(),
        }
    }
    fn activate_app(&mut self, i: usize, b: String, cx: &mut Context<Self>) {
        let id = &self.saved.machines[i].id;
        let catalog = &self.states[id].catalog;
        let Some(target) = catalog.target(&b) else {
            self.message = "App unavailable. Refresh the catalog.".into();
            return;
        };
        match target {
            LaunchTarget::Choose(_) => {
                self.filter = Some((id.clone(), b));
                self.tab = Tab::Windows;
                self.query.clear();
                self.reset();
                self.preview(cx)
            }
            _ => {
                let machine = &self.saved.machines[i];
                if matches!(target, LaunchTarget::Mirror(_))
                    && !self.privacy.unwrap_or(machine.settings.privacy)
                {
                    let app = &catalog.apps[&b];
                    if let Some(icon) = &app.icon {
                        // Icon lookup is optional. It must never block a launch on failure.
                        let _ = machine.mirror_identity(
                            &settings::data(),
                            false,
                            &b,
                            &app.name,
                            &icon.bytes,
                        );
                    }
                }
                self.connect(i, target, self.privacy, cx)
            }
        }
    }
    fn activate(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.selected() else {
            return;
        };
        let i = r.machine;
        match r.action {
            RowAction::Manage(action) => {
                if let Err(e) = self.manage(action, i, r.name, cx) {
                    self.message = e.to_string()
                }
            }
            RowAction::App { .. } => self.activate_app(i, r.bundle, cx),
            RowAction::Window => {
                if let Some(w) = r.window {
                    self.connect(i, w.target(), self.privacy, cx)
                }
            }
            RowAction::Desktop {
                virtual_display,
                private,
            } => self.connect(
                i,
                LaunchTarget::Desktop { virtual_display },
                private.or(self.privacy),
                cx,
            ),
            RowAction::Setting { change, .. } => {
                let mut next = self.saved.clone();
                change(&mut next.machines[i].settings);
                if let Err(e) = self.commit(next) {
                    self.message = e.to_string()
                }
                if !self.previews_enabled(&self.saved.machines[i]) {
                    self.clear_preview(cx)
                }
            }
        }
        cx.notify()
    }
    fn pin(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.selected() else {
            return;
        };
        if !r.action.can_pin() {
            return;
        }
        let m = &self.saved.machines[r.machine];
        let result = if r.action.main_display() {
            let base = settings::data();
            desktop_pin::set(
                &base,
                m,
                self.saved.machines.len() > 1,
                !desktop_pin::pinned(&base, m),
            )
        } else {
            let Some(app) = self.states[&m.id].catalog.apps.get(&r.bundle) else {
                return;
            };
            remote::pin(m, m.id == self.saved.default, &r.bundle, app)
        };
        self.message = match result {
            Ok(true) => "Added to launcher".into(),
            Ok(false) => "Removed from launcher".into(),
            Err(e) => e.to_string(),
        };
        cx.notify()
    }
    fn favorite(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.selected()
            && matches!(r.action, RowAction::App { .. })
        {
            let mut next = self.saved.clone();
            let favorites = &mut next.machines[r.machine].settings.favorites;
            if !favorites.remove(&r.bundle) {
                favorites.insert(r.bundle.clone());
            }
            if let Err(e) = self.commit(next) {
                self.message = e.to_string()
            }
            let i = self
                .rows()
                .iter()
                .position(|x| x.machine == r.machine && x.bundle == r.bundle)
                .unwrap_or(0);
            self.select(i, cx)
        }
    }
    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll = Default::default();
        let k = &e.keystroke;
        if k.modifiers.control || (cfg!(target_os = "macos") && k.modifiers.platform) {
            match k.key.as_str() {
                "q" if cfg!(target_os = "macos") && k.modifiers.platform => cx.quit(),
                "r" => self.refresh(None, cx),
                "d" => self.favorite(cx),
                "p" => self.pin(cx),
                "," => self.switch(Tab::Settings, cx),
                "i" => self.switch(Tab::Machines, cx),
                "u" => {
                    self.query.clear();
                    self.reset();
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if k.modifiers.platform || k.modifiers.alt {
            return;
        }
        match k.key.as_str() {
            "escape"
                if self.tab == Tab::Machines
                    && !matches!(self.editor, Editor::List)
                    && !self.saved.machines.is_empty() =>
            {
                self.switch(Tab::Machines, cx)
            }
            "escape" if self.filter.is_some() && self.query.is_empty() => {
                self.switch(Tab::Apps, cx)
            }
            "escape" if self.query.is_empty() => cx.quit(),
            "escape" => {
                self.query.clear();
                self.reset();
            }
            "tab" => {
                let i = TABS.iter().position(|(t, _)| *t == self.tab).unwrap();
                let n = TABS.len();
                self.switch(
                    TABS[(i + if k.modifiers.shift { n - 1 } else { 1 }) % n].0,
                    cx,
                );
                return;
            }
            "up" => {
                self.select(self.selection.saturating_sub(1), cx);
                return;
            }
            "down" => {
                self.select(self.selection + 1, cx);
                return;
            }
            "enter" => {
                self.activate(cx);
                return;
            }
            "backspace" => {
                self.query.pop();
                self.reset();
            }
            _ => {
                if !matches!(self.editor, Editor::Actions(_) | Editor::Remove(_))
                    && let Some(ch) = &k.key_char
                    && !ch.chars().any(char::is_control)
                    && self.query.len() < 320
                {
                    self.query.push_str(ch);
                    self.reset();
                } else {
                    return;
                }
            }
        }
        self.preview(cx);
        cx.notify();
    }
}

// GPUI 0.2 panics on some Wayland/Vulkan initialization failures. Only the
// first window creation may fall back. Queue no queries or launches until
// the first draw succeeds, then restore ordinary panic reporting.
fn run_palette(saved: Machines, args: LaunchArgs) -> bool {
    static READY: AtomicBool = AtomicBool::new(false);
    panic::set_hook(Box::new(|_| {}));
    let result = panic::catch_unwind(move || {
        Application::new().run(move |cx| {
            let size = size(px(768.), px(488.));
            let bounds = Bounds::centered(None, size, cx);
            cx.on_window_closed(|cx| cx.quit()).detach();
            let pending = match &args.action {
                Action::Open(b) => Some(b.clone()),
                _ => None,
            };
            let window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        app_id: Some("frostlight-launcher".into()),
                        titlebar: None,
                        is_resizable: false,
                        window_min_size: Some(size),
                        ..Default::default()
                    },
                    |window, cx| {
                        cx.new(|cx| {
                            let view = Palette::new(saved, args, cx);
                            window.focus(&view.focus);
                            view
                        })
                    },
                )
                .expect("GPUI could not open a launcher window");
            READY.store(true, Ordering::Release);
            drop(panic::take_hook());
            window
                .update(cx, |view, _, cx| view.refresh(pending, cx))
                .expect("launcher closed");
            cx.activate(true);
        });
    });
    if !READY.load(Ordering::Acquire) {
        drop(panic::take_hook());
        return false;
    }
    if let Err(panic) = result {
        panic::resume_unwind(panic);
    }
    true
}

fn main() -> anyhow::Result<()> {
    let mut args = env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("--build-profile") => {
            println!("{}", if cfg!(apple_session) { "full" } else { "core" });
            return Ok(());
        }
        Some("--password") => {
            #[cfg(not(apple_session))]
            anyhow::bail!("Apple sign-in is unavailable in this build");
            #[cfg(apple_session)]
            return ui::password::open()
                .map_err(|err| anyhow::anyhow!("Frostlight sign-in unavailable: {err}"));
        }
        Some("--help" | "-h") => {
            println!("frostlight launcher [--machine HOST] [--private | --no-private] [--windows | --machines | BUNDLE | --choose BUNDLE]
{ADD_HELP}
FROSTLIGHT_LAUNCHER=auto|gpui|sdl selects the palette or the SDL window picker.");
            return Ok(());
        }
        Some("--pin-desktop") => {
            let (selector, rest) = settings::machine_args(args.skip(1))?;
            anyhow::ensure!(rest.is_empty(), "Expected --pin-desktop [--machine HOST]");
            let saved = Machines::load()?;
            let m = saved.resolve(selector.as_deref())?;
            desktop_pin::set(&settings::data(), m, saved.machines.len() > 1, true)?;
            return Ok(());
        }
        Some("--add-machine") => {
            let Some(host) = args.nth(1).filter(|_| args.next().is_none()) else {
                anyhow::bail!("{ADD_HELP}");
            };
            return machines::add_machine(host);
        }
        _ => {}
    }

    let backend = env::var_os("FROSTLIGHT_LAUNCHER").unwrap_or_default();
    anyhow::ensure!(
        matches!(backend.to_str(), Some("" | "auto" | "gpui" | "sdl")),
        "Expected FROSTLIGHT_LAUNCHER=auto, gpui or sdl"
    );
    let saved = Machines::load()?;
    let request = LaunchArgs::parse(&saved, args)?;
    #[cfg(target_os = "linux")]
    let named = {
        // GPUI needs a named display. SDL also supports Wayland's default
        // socket when the session only sets XDG_SESSION_TYPE.
        let named = env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty());
        anyhow::ensure!(
            named || env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland"),
            "Run frostlight launcher in a Wayland session. {ADD_HELP}"
        );
        named
    };
    #[cfg(target_os = "macos")]
    let named = true;
    let fallback = request.sdl_args(&saved);
    if backend != "sdl" && named && run_palette(saved, request) {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    anyhow::ensure!(
        backend != "gpui",
        "GPUI could not start. Check WAYLAND_DISPLAY and Vulkan or set FROSTLIGHT_LAUNCHER=sdl."
    );
    #[cfg(target_os = "macos")]
    anyhow::ensure!(
        backend != "gpui",
        "GPUI could not start. Run from a macOS desktop session or set FROSTLIGHT_LAUNCHER=sdl."
    );
    let args = fallback?;
    if backend != "sdl" {
        eprintln!("GPUI unavailable. Switching to SDL.");
    }
    let mut viewer = Command::new(env::current_exe()?.with_file_name("frostlight"));
    #[cfg(target_os = "linux")]
    if !named {
        viewer.env_remove("WAYLAND_DISPLAY");
    }
    let error = viewer.args(args).exec();
    anyhow::bail!("Could not start the Frostlight viewer: {error}")
}
