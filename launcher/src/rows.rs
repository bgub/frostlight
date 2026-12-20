use super::{Palette, RemoteWindow, Settings, Tab};

#[derive(Clone, Copy)]
pub(super) enum RowAction {
    App {
        multiple: bool,
    },
    Window,
    Desktop {
        virtual_display: bool,
        private: Option<bool>,
    },
    Setting {
        help: &'static str,
        change: fn(&mut Settings),
    },
    Manage(super::Manage),
}
impl RowAction {
    pub(super) fn main_display(self) -> bool {
        matches!(
            self,
            Self::Desktop {
                virtual_display: false,
                private: None
            }
        )
    }
    pub(super) fn can_pin(self) -> bool {
        self.main_display() || matches!(self, Self::App { .. } | Self::Window)
    }
}

#[derive(Clone)]
pub(super) struct Row {
    pub(super) machine: usize,
    pub(super) name: String,
    pub(super) detail: String,
    pub(super) bundle: String,
    pub(super) window: Option<RemoteWindow>,
    pub(super) action: RowAction,
}
impl Row {
    fn main_display() -> Self {
        Self::simple(
            "Main display",
            "Mirror the Mac’s primary display",
            RowAction::Desktop {
                virtual_display: false,
                private: None,
            },
        )
    }
    fn desktop_result(query: &str) -> Option<Self> {
        // Keep favorites and the initial app selection intact.
        if query.trim().is_empty() {
            return None;
        }
        let mut desktop = Self::main_display();
        desktop.name = "Desktop (Mac)".into();
        desktop.detail = "Main display".into();
        Some(desktop)
    }
    fn matches(&self, query: &str) -> bool {
        let text = format!("{} {}", self.name, self.detail).to_lowercase();
        query.split_whitespace().all(|word| text.contains(word))
    }
    pub(super) fn key(&self, saved: &super::Machines) -> Option<super::PreviewKey> {
        self.window
            .as_ref()
            .map(|w| (saved.machines[self.machine].id.clone(), w.id, w.pid))
    }
    pub(super) fn simple(name: &str, detail: &str, action: RowAction) -> Self {
        Self {
            machine: 0,
            name: name.into(),
            detail: detail.into(),
            bundle: String::new(),
            window: None,
            action,
        }
    }
}
impl Palette {
    pub(super) fn rows(&self) -> Vec<Row> {
        if self.tab == Tab::Machines {
            return self.machine_rows();
        }
        let mut rows = vec![];
        for (i, m) in self.saved.machines.iter().enumerate() {
            if self.scope.as_ref().is_some_and(|id| id != &m.id) {
                continue;
            }
            let state = &self.states[&m.id];
            let catalog = &state.catalog;
            let mut group: Vec<Row> = match self.tab {
                Tab::Apps => {
                    let mut apps: Vec<_> = catalog.apps.iter().collect();
                    apps.sort_by_key(|(b, a)| {
                        (
                            !m.settings.favorites.contains(*b),
                            !a.running,
                            a.name.to_lowercase(),
                        )
                    });
                    let mut group: Vec<_> = apps
                        .into_iter()
                        .map(|(b, a)| {
                            let count = a.windows.len();
                            let detail = match count {
                                0 if a.running => "Running".into(),
                                0 => "Installed".into(),
                                1 => "1 window".into(),
                                n => format!("{n} windows"),
                            };
                            Row {
                                machine: i,
                                name: a.name.clone(),
                                detail,
                                bundle: b.clone(),
                                window: a.windows.first().map(|&i| catalog.windows[i].clone()),
                                action: RowAction::App {
                                    multiple: count > 1,
                                },
                            }
                        })
                        .collect();
                    group.extend(Row::desktop_result(&self.query));
                    group
                }
                Tab::Windows => catalog
                    .windows
                    .iter()
                    .filter(|w| {
                        self.filter
                            .as_ref()
                            .is_none_or(|(id, b)| *id == m.id && *b == w.bundle)
                    })
                    .map(|w| Row {
                        machine: i,
                        name: w.title.clone(),
                        detail: catalog.apps[&w.bundle].name.clone(),
                        bundle: w.bundle.clone(),
                        window: Some(w.clone()),
                        action: RowAction::Window,
                    })
                    .collect(),
                Tab::Desktop => vec![
                    Row::main_display(),
                    Row::simple(
                        "Virtual display",
                        "Create a separate, resizable display",
                        RowAction::Desktop {
                            virtual_display: true,
                            private: None,
                        },
                    ),
                    Row::simple(
                        "Private virtual display",
                        "Create a virtual display and blank physical Mac screens",
                        RowAction::Desktop {
                            virtual_display: true,
                            private: Some(true),
                        },
                    ),
                ],

                Tab::Settings if self.settings_id == m.id => {
                    let mut settings = m.settings.rows();
                    if self.saved.machines.len() > 1 {
                        settings.insert(
                            0,
                            Row::simple(
                                "Stream defaults for",
                                &m.host,
                                RowAction::Manage(super::Manage::Cycle),
                            ),
                        );
                    }
                    settings
                }
                Tab::Settings => continue,
                Tab::Machines => unreachable!(),
            };
            for r in &mut group {
                r.machine = i;
                if self.saved.machines.len() > 1 && self.tab != Tab::Settings {
                    if self.tab == Tab::Desktop {
                        r.name = format!("{} · {}", m.host, r.name)
                    } else {
                        r.detail = format!("{} · {}", m.host, r.detail)
                    }
                }
            }
            rows.extend(group);
        }
        if !self.query.is_empty() {
            let query = self.query.to_lowercase();
            rows.retain(|r| r.matches(&query));
            rows.sort_by_key(|r| !r.name.to_lowercase().starts_with(&query));
        }
        rows
    }
}

fn next(values: &[u32], current: u32) -> u32 {
    values
        .iter()
        .copied()
        .find(|x| *x > current)
        .unwrap_or(values[0])
}

impl Settings {
    fn rows(&self) -> Vec<Row> {
        let toggle = |on| if on { "On" } else { "Off" };
        let setting = |name: &str, value: &str, help, change: fn(&mut Settings)| {
            Row::simple(name, value, RowAction::Setting { help, change })
        };
        vec![
            setting(
                "Maximum bitrate",
                &format!("{} Mbps", self.mbps),
                "frostlight reduces bitrate when frames back up and recovers up to this limit.",
                |s| s.mbps = next(&[4, 8, 12, 20, 32, 50], s.mbps),
            ),
            setting(
                "Cursor size",
                &format!("{}%", self.cursor),
                "Scale the Mac pointer independently of window size.",
                |s| s.cursor = next(&[50, 65, 80, 100, 120], s.cursor),
            ),
            setting(
                "Audio",
                toggle(!self.muted),
                "Play the selected app or desktop audio when connecting.",
                |s| s.muted = !s.muted,
            ),
            setting(
                "Resize on Mac",
                toggle(self.resize),
                "Match the Mac window or virtual display to the viewer.",
                |s| s.resize = !s.resize,
            ),
            setting(
                "Desktop mode",
                if self.windowed {
                    "Windowed"
                } else {
                    "Fullscreen"
                },
                "Choose whether a desktop session starts fullscreen or in a window.",
                |s| s.windowed = !s.windowed,
            ),
            setting(
                "On-screen keyboard",
                toggle(self.keyboard),
                "Show the US keyboard when a new session opens.",
                |s| s.keyboard = !s.keyboard,
            ),
            setting(
                "App shortcuts",
                if self.omarchy_shortcuts {
                    "Omarchy"
                } else {
                    "Standard"
                },
                "Omarchy restores Super+A/C/X/V remapped by the compositor. Standard forwards received modifiers.",
                |s| s.omarchy_shortcuts = !s.omarchy_shortcuts,
            ),
            setting(
                "Capture app shortcuts",
                toggle(self.capture_shortcuts),
                "Ask the compositor to forward shortcuts in windowed mirrors. Ctrl+Shift+Esc disconnects.",
                |s| s.capture_shortcuts = !s.capture_shortcuts,
            ),
            setting(
                "View only",
                toggle(self.view_only),
                "Disable pointer and keyboard input for new sessions.",
                |s| s.view_only = !s.view_only,
            ),
            setting(
                "Live previews",
                toggle(self.previews),
                "Show the selected window in this palette. Previews stay in memory.",
                |s| s.previews = !s.previews,
            ),
            setting(
                "Clipboard and files",
                toggle(self.clipboard),
                "Share text, images and files on copy, paste or drop. Off in view-only mode.",
                |s| s.clipboard = !s.clipboard,
            ),
            setting(
                "Privacy mode",
                toggle(self.privacy),
                "Blank physical Mac displays during sessions and lock the Mac on local input or disconnect. Requires a virtual display.",
                |s| s.privacy = !s.privacy,
            ),
            setting(
                "QUIC transport",
                toggle(self.quic),
                "Use SSH-bootstrapped QUIC for streaming (unreliable audio datagrams and prioritized streams). Falls back to SSH if UDP is unavailable.",
                |s| s.quic = !s.quic,
            ),
        ]
    }
}

#[test]
fn settings_actions_follow_the_row() {
    let mut settings = Settings::default();
    assert!(!settings.privacy && !settings.quic);
    let rows = settings.rows();
    for row in rows.iter().rev() {
        let RowAction::Setting { change, .. } = row.action else {
            panic!()
        };
        change(&mut settings);
    }
    assert_eq!((settings.mbps, settings.cursor), (32, 100));
    assert!(
        settings.muted
            && settings.windowed
            && settings.keyboard
            && settings.view_only
            && settings.privacy
            && settings.quic
    );
    assert!(settings.omarchy_shortcuts && settings.capture_shortcuts);
    assert!(!settings.resize && !settings.previews && !settings.clipboard);
}

#[test]
fn desktop_search_and_pin_actions() {
    assert!(Row::desktop_result("").is_none());
    assert!(Row::desktop_result("  ").is_none());
    for query in ["desktop", "mac desktop", "main display"] {
        let r = Row::desktop_result(query).unwrap();
        assert!(r.matches(query));
        assert!(!r.matches("messages"));
        assert!(r.action.main_display() && r.action.can_pin());
        assert!(r.window.is_none() && r.bundle.is_empty());
        assert!(!matches!(r.action, RowAction::App { .. }));
    }
    for private in [Some(true), None] {
        assert!(
            !RowAction::Desktop {
                virtual_display: true,
                private
            }
            .can_pin()
        );
    }
    assert!(RowAction::App { multiple: true }.can_pin());
    assert!(RowAction::Window.can_pin());
}
