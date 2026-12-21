use super::{Machines, Palette, Row, RowAction, Settings, State, Tab, connection, pins, settings};
use anyhow::Result;
use gpui::Context;
use settings::Machine;
use std::{collections::BTreeSet, fs};

#[derive(Clone, Copy)]
pub(super) enum Manage {
    Add,
    Select,
    Save,
    Alias,
    Test,
    Edit,
    Default,
    Remove,
    Confirm,
    Cancel,
    Defaults,
    Cycle,
}
pub(super) enum Editor {
    List,
    Edit(Option<usize>, Vec<String>),
    Actions(usize),
    Remove(usize),
}

fn aliases(config: &str) -> Vec<String> {
    let mut hosts = BTreeSet::new();
    for line in config.lines() {
        let mut words = line
            .split('#')
            .next()
            .unwrap()
            .split(|c: char| c.is_whitespace() || c == '=')
            .filter(|s| !s.is_empty());
        if words.next().is_some_and(|k| k.eq_ignore_ascii_case("host")) {
            for word in words {
                let host = word.trim_matches('"');
                if !host.contains('@') && connection::destination(host) {
                    hosts.insert(host.to_string());
                }
            }
        }
    }
    hosts.into_iter().collect()
}
// Select once when adding a Mac. Loading saved settings must never depend on
// the session of the launcher, viewer or systemd user manager.
fn new_settings(desktop: &str, omarchy_version: &std::path::Path) -> Settings {
    Settings {
        omarchy_shortcuts: desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("Hyprland"))
            && omarchy_version.is_file(),
        ..Settings::default()
    }
}

#[test]
fn initial_shortcuts_require_omarchy_and_hyprland() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let version = tmp.path().join("version");
    assert!(!new_settings("Hyprland", &version).omarchy_shortcuts);
    fs::write(&version, "4")?;
    let initial = new_settings("hyprland:wlroots", &version);
    assert!(initial.omarchy_shortcuts);
    for desktop in ["", "GNOME", "KDE", "sway"] {
        assert!(!new_settings(desktop, &version).omarchy_shortcuts);
    }
    fs::remove_file(version)?;
    let saved: Settings = serde_json::from_slice(&serde_json::to_vec(&initial)?)?;
    assert!(saved.omarchy_shortcuts);
    Ok(())
}

fn add_entry(machines: &mut Machines, host: String) -> Result<usize> {
    let index = machines.machines.len();
    let id =
        fs::read_to_string("/proc/sys/kernel/random/uuid")?.replace('-', "")[..16].to_string();
    let settings = if index == 0 && !Machines::path().exists() && settings::config().exists() {
        serde_json::from_slice(&fs::read(settings::config())?)?
    } else {
        new_settings(
            &std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
            std::path::Path::new("/usr/share/omarchy/version"),
        )
    };
    if index == 0 {
        machines.default = id.clone()
    }
    machines.machines.push(Machine { id, host, settings });
    Ok(index)
}
// Use the same migration, validation and lock as the editor. Adding a Mac
// from a terminal never tests SSH or changes its authentication settings.
pub(super) fn add_machine(host: String) -> Result<()> {
    let saved = Machines::load()?;
    let mut next = saved.clone();
    let index = add_entry(&mut next, host)?;
    let next = commit_at(&Machines::path(), &saved, next)?;
    println!(
        "Saved Mac. Run frostlight --machine {} launcher to connect.",
        next.machines[index].host
    );
    pins::sync(&settings::data(), &next, None, None)
}

impl Palette {
    pub(super) fn edit(&mut self, index: Option<usize>) {
        self.query = index
            .map(|i| self.saved.machines[i].host.clone())
            .unwrap_or_default();
        let config = fs::read_to_string(settings::home().join(".ssh/config")).unwrap_or_default();
        self.editor = Editor::Edit(index, aliases(&config));
        self.reset();
    }
    pub(super) fn machine_rows(&self) -> Vec<Row> {
        use Manage::*;
        let mut rows = vec![];
        let mut add = |i, name: &str, detail: &str, action| {
            let mut row = Row::simple(name, detail, RowAction::Manage(action));
            row.machine = i;
            rows.push(row)
        };
        let query = self.query.to_lowercase();
        match &self.editor {
            Editor::List => {
                for (i, m) in self.saved.machines.iter().enumerate() {
                    let state = &self.states[&m.id];
                    let status = if state.loading {
                        "Testing…"
                    } else if state.online {
                        "Online"
                    } else {
                        "Offline"
                    };
                    let default = if m.id == self.saved.default {
                        "Default · "
                    } else {
                        ""
                    };
                    if m.host.to_lowercase().contains(&query) {
                        add(i, &m.host, &format!("{default}{status}"), Select)
                    }
                }
                add(0, "Add Mac", "SSH destination", Add);
            }
            Editor::Edit(index, hosts) => {
                add(
                    0,
                    if index.is_some() {
                        "Save changes"
                    } else {
                        "Add Mac"
                    },
                    if self.query.is_empty() {
                        "Type above or select an alias"
                    } else {
                        &self.query
                    },
                    Save,
                );
                for host in hosts.iter().filter(|h| h.to_lowercase().contains(&query)) {
                    add(0, host, "SSH alias", Alias);
                }
            }
            Editor::Actions(i) => {
                let i = *i;
                add(i, "Test connection", "Check permissions", Test);
                add(i, "Stream defaults", "Settings", Defaults);
                add(i, "Edit Mac", "SSH destination", Edit);
                if self.saved.machines[i].id != self.saved.default {
                    add(i, "Make default", "Default for CLI commands", Default)
                }
                add(i, "Remove Mac", "Forget this Mac", Remove);
                add(i, "Back", "All machines", Cancel);
            }
            Editor::Remove(i) => {
                add(*i, "Cancel", "Keep this Mac", Cancel);
                add(*i, "Remove Mac", "Forget settings and pins", Confirm);
            }
        }
        rows
    }
    pub(super) fn edit_saved<T>(&mut self, f: impl FnOnce(&mut Machines) -> Result<T>) -> Result<T> {
        let mut next = self.saved.clone();
        let value = f(&mut next)?;
        self.saved = commit_at(&Machines::path(), &self.saved, next)?;
        self.message.clear();
        Ok(value)
    }
    pub(super) fn manage(
        &mut self,
        action: Manage,
        i: usize,
        name: String,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        use Manage::*;
        self.message.clear();
        match action {
            Add => self.edit(None),
            Edit => self.edit(Some(i)),
            Select => {
                self.editor = Editor::Actions(i);
                self.query.clear();
                self.reset()
            }
            Remove => {
                self.editor = Editor::Remove(i);
                self.reset()
            }
            Cancel => self.switch(Tab::Machines, cx),
            Test => self.fetch(i, None, cx),
            Defaults | Cycle => {
                let index = if matches!(action, Cycle) {
                    (i + 1) % self.saved.machines.len()
                } else {
                    i
                };
                self.settings_id = self.saved.machines[index].id.clone();
                self.switch(Tab::Settings, cx)
            }
            Default => {
                self.edit_saved(|next| {
                    next.default = next.machines[i].id.clone();
                    Ok(())
                })?;
                self.settings_id = self.saved.default.clone();
                self.switch(Tab::Machines, cx)
            }
            Confirm => {
                let removed = self.edit_saved(|next| {
                    let removed = next.machines.remove(i);
                    if removed.id == next.default {
                        next.default = next
                            .machines
                            .first()
                            .map(|m| m.id.clone())
                            .unwrap_or_default();
                    }
                    Ok(removed)
                })?;
                self.settings_id = self.saved.default.clone();
                self.states.remove(&removed.id);
                self.switch(Tab::Machines, cx);
                pins::sync(&settings::data(), &self.saved, Some(&removed), None)?;
            }
            Alias | Save => {
                let Editor::Edit(index, _) = self.editor else {
                    return Ok(());
                };
                let host = if matches!(action, Alias) {
                    name
                } else {
                    self.query.clone()
                };
                let (index, previous) = self.edit_saved(|next| {
                    let previous = index.and_then(|i| next.machines.get(i).cloned());
                    let index = if let Some(i) = index {
                        next.machines[i].host = host;
                        i
                    } else {
                        add_entry(next, host)?
                    };
                    Ok((index, previous))
                })?;
                let m = &self.saved.machines[index];
                self.settings_id = m.id.clone();
                let state = self.states.entry(m.id.clone()).or_default();
                *state = State {
                    generation: state.generation,
                    preview_busy: state.preview_busy,
                    ..State::default()
                };
                self.clear_preview(cx);
                self.fetch(index, None, cx);
                self.switch(Tab::Machines, cx);
                self.select(index, cx);
                let renamed = previous
                    .as_ref()
                    .map(|old| (old, self.saved.machines[index].host.as_str()));
                pins::sync(&settings::data(), &self.saved, None, renamed)?;
            }
        }
        Ok(())
    }
}

#[test]
fn literal_aliases_only() {
    assert_eq!(
        aliases(
            "Host desk * !foo a?b # ignored\nhost=studio desk\n IdentityFile secret\nHost -bad"
        ),
        ["desk", "studio"]
    );
}

// Lock a stable sibling, since the JSON inode changes on every atomic save.
// Never use stale array indices after a machine edit in a second launcher.
fn commit_at(path: &std::path::Path, base: &Machines, mut next: Machines) -> Result<Machines> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let latest = Machines::load_from(path)?;
    if &latest != base {
        let same_layout = |a: &Machines| {
            a.default == base.default
                && a.machines
                    .iter()
                    .map(|m| (&m.id, &m.host))
                    .eq(base.machines.iter().map(|m| (&m.id, &m.host)))
        };
        anyhow::ensure!(
            same_layout(&latest) && same_layout(&next),
            "Mac list changed in another launcher. Reopen before editing."
        );
        for ((before, current), desired) in base
            .machines
            .iter()
            .zip(&latest.machines)
            .zip(&mut next.machines)
        {
            desired.settings =
                merge_settings(&before.settings, &current.settings, &desired.settings)?;
        }
    }
    next.validate()?;
    settings::atomic_write(path.into(), &serde_json::to_vec_pretty(&next)?)?;
    Ok(next)
}

fn merge_field<T: PartialEq + Clone>(base: &T, current: &T, desired: &T) -> Result<T> {
    if desired == base {
        return Ok(current.clone());
    }
    anyhow::ensure!(
        current == base || current == desired,
        "Setting changed in another launcher. Reopen before editing."
    );
    Ok(desired.clone())
}

fn merge_settings(base: &Settings, current: &Settings, desired: &Settings) -> Result<Settings> {
    let mut favorites = current.favorites.clone();
    for removed in base.favorites.difference(&desired.favorites) {
        favorites.remove(removed);
    }
    favorites.extend(desired.favorites.difference(&base.favorites).cloned());
    // Construct every field so a new preference must define its merge behavior.
    macro_rules! merge {
        ($($field:ident),*) => {
            Settings {
                favorites,
                $($field: merge_field(&base.$field, &current.$field, &desired.$field)?),*
            }
        };
    }
    Ok(merge!(
        unlock_command,
        mbps,
        cursor,
        muted,
        keyboard,
        omarchy_shortcuts,
        capture_shortcuts,
        resize,
        windowed,
        view_only,
        previews,
        clipboard
    ))
}

#[test]
fn two_launchers_preserve_independent_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("machines.json");
    let base = Machines {
        default: "0123456789abcdef".into(),
        machines: vec![Machine {
            id: "0123456789abcdef".into(),
            host: "studio".into(),
            ..Default::default()
        }],
    };
    commit_at(&path, &Machines::default(), base.clone())?;
    let mut a = base.clone();
    a.machines[0].settings.muted = true;
    a.machines[0].settings.favorites.insert("one".into());
    let mut b = base.clone();
    b.machines[0].settings.mbps = 8;
    b.machines[0].settings.favorites.insert("two".into());
    std::thread::scope(|scope| -> Result<()> {
        let first = scope.spawn(|| commit_at(&path, &base, a));
        let second = scope.spawn(|| commit_at(&path, &base, b));
        first.join().unwrap()?;
        second.join().unwrap()?;
        Ok(())
    })?;
    let saved = Machines::load_from(&path)?;
    let s = &saved.machines[0].settings;
    assert!(s.muted && s.mbps == 8 && s.favorites.len() == 2);
    let mut conflict = base.clone();
    conflict.machines[0].settings.mbps = 12;
    assert!(commit_at(&path, &base, conflict).is_err());
    assert!(commit_at(&path, &base, Machines::default()).is_err());
    assert!(Machines::load_from(&path)? == saved);
    Ok(())
}
