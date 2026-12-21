// Desktop entry pinning for both main displays and individual Mac apps.
use crate::{
    remote::ApplicationInfo,
    rows::RowAction,
    settings::{
        Machine, Machines, atomic_write, atomic_write_new, data, desktop_exec, desktop_name, home,
        valid,
    },
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn desktop_entry(base: &Path, m: &Machine) -> PathBuf {
    base.join("applications")
        .join(format!("frostlight-desktop-{}.desktop", m.id))
}

pub fn app_entry(base: &Path, m: &Machine, bundle: &str) -> PathBuf {
    base.join("applications")
        .join(format!("{}.desktop", m.pin_id(bundle)))
}

fn read_desktop_owned(path: &Path, id: &str) -> Option<String> {
    let marker = format!("X-Frostlight-Desktop={id}");
    path.symlink_metadata().ok().filter(|m| m.is_file())?;
    fs::read_to_string(path)
        .ok()
        .filter(|s| s.lines().any(|line| line == marker))
}

pub fn desktop_pinned(base: &Path, m: &Machine) -> bool {
    read_desktop_owned(&desktop_entry(base, m), &m.id).is_some()
}

pub fn is_pinned(m: &Machine, action: RowAction, bundle: &str) -> bool {
    let base = data();
    if action.main_display() {
        desktop_pinned(&base, m)
    } else {
        app_entry(&base, m, bundle).is_file()
    }
}

fn desktop_contents(m: &Machine, multiple: bool) -> Result<String> {
    let label = if multiple { &m.host } else { "Mac" };
    let exe = desktop_exec(&home().join(".local/bin/frostlight"))?;
    // Leave windowed mode unset so the viewer reads today's defaults.
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Desktop ({label})\nComment=Mirror the main display of {} with frostlight\nExec={exe} desktop --machine {}\nIcon=computer\nStartupWMClass=frostlight-desktop-{}\nCategories=Network;RemoteAccess;\nKeywords=Mac;Desktop;Screen;Share;Remote;Frostlight;\nX-Frostlight-Desktop={}\n",
        m.host,
        m.selector(),
        m.id,
        m.id
    ))
}

pub fn set_desktop(base: &Path, m: &Machine, multiple: bool, enabled: bool) -> Result<bool> {
    let path = desktop_entry(base, m);
    let existing = read_desktop_owned(&path, &m.id);
    if !enabled {
        ensure!(existing.is_some(), "Not a frostlight desktop shortcut");
        fs::remove_file(path)?;
        return Ok(false);
    }
    let text = desktop_contents(m, multiple)?;
    if let Some(current) = existing {
        if current != text {
            atomic_write(path, text.as_bytes())?;
        }
    } else {
        // Refuse collisions, including dangling symlinks and concurrent creates.
        atomic_write_new(path, text.as_bytes()).context("Cannot create desktop shortcut")?;
    }
    Ok(true)
}

fn pin_app_in(
    base: &Path,
    m: &Machine,
    bundle: &str,
    name: &str,
    icon: &[u8],
) -> Result<bool> {
    ensure!(valid(bundle), "Unsupported app identifier");
    let file = app_entry(base, m, bundle);
    let id = m.pin_id(bundle);
    let icon_file = base.join(m.icon(bundle));
    if file.exists() {
        ensure!(
            fs::read_to_string(&file)?.contains("\nX-Beam-Remote=true\n"),
            "Existing launcher is not owned by frostlight"
        );
        fs::remove_file(file)?;
        let _ = fs::remove_file(icon_file);
        return Ok(false);
    }
    let name = desktop_name(name);
    ensure!(icon.starts_with(b"\x89PNG"), "Missing app icon");
    atomic_write(icon_file.clone(), icon)?;
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName={name} ({})\nComment=Open with frostlight\nExec={}\nIcon={}\nStartupWMClass={id}\nCategories=Network;RemoteAccess;\nX-Beam-Remote=true\n",
        m.host,
        m.desktop_command(bundle)?,
        icon_file.display()
    );
    atomic_write(file, desktop.as_bytes())?;
    Ok(true)
}

pub fn toggle(
    m: &Machine,
    multiple: bool,
    action: RowAction,
    bundle: &str,
    app: Option<&ApplicationInfo>,
) -> Result<Option<bool>> {
    let base = data();
    if action.main_display() {
        return Ok(Some(set_desktop(
            &base,
            m,
            multiple,
            !desktop_pinned(&base, m),
        )?));
    }
    let Some(app) = app else {
        return Ok(None);
    };
    let icon = app.icon.as_ref().map_or(&[][..], |i| i.bytes.as_slice());
    Ok(Some(pin_app_in(&base, m, bundle, &app.name, icon)?))
}

fn update_app_pins(base: &Path, m: &Machine, new_host: Option<&str>) -> Result<()> {
    let dir = base.join("applications");
    if !dir.exists() {
        return Ok(());
    }
    let prefix = m.pin_id("");
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        let Some(bundle) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(&prefix))
            .and_then(|n| n.strip_suffix(".desktop"))
        else {
            continue;
        };
        if !valid(bundle) {
            continue;
        }
        let entry = fs::read_to_string(&path)?;
        if !entry.contains("\nX-Beam-Remote=true\n") {
            continue;
        }
        if let Some(host) = new_host {
            let updated = entry.replace(
                &format!(" ({})\nComment=", m.host),
                &format!(" ({host})\nComment="),
            );
            atomic_write(path, updated.as_bytes())?;
        } else {
            fs::remove_file(&path)?;
            let _ = fs::remove_file(base.join(m.icon(bundle)));
        }
    }
    Ok(())
}

// Adding, renaming, or removing a Mac updates visible names and cleans up removed pins.
pub fn sync(
    base: &Path,
    saved: &Machines,
    removed: Option<&Machine>,
    renamed: Option<(&Machine, &str)>,
) -> Result<()> {
    if let Some(m) = removed {
        if desktop_pinned(base, m) {
            set_desktop(base, m, false, false)?;
        }
        update_app_pins(base, m, None)?;
    }
    for m in &saved.machines {
        if desktop_pinned(base, m) {
            set_desktop(base, m, saved.machines.len() > 1, true)?;
        }
    }
    if let Some((old, new_host)) = renamed
        && old.host != new_host
    {
        update_app_pins(base, old, Some(new_host))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, process::Command};

    fn machine(id: &str, host: &str) -> Machine {
        Machine {
            id: id.into(),
            host: host.into(),
            ..Default::default()
        }
    }

    #[test]
    fn desktop_entry_round_trip() -> Result<()> {
        let root = tempfile::tempdir()?;
        let id = "test.frostlight.Example";
        let m = machine("0123456789abcdef", "studio");
        let file = app_entry(root.path(), &m, id);
        assert!(pin_app_in(root.path(), &m, id, "Example", b"\x89PNG")?);
        let entry = fs::read_to_string(&file)?;
        assert!(entry.contains("Name=Example (studio)"));
        assert!(entry.contains("remote test.frostlight.Example --machine id:0123456789abcdef"));
        assert!(
            Command::new("desktop-file-validate")
                .arg(&file)
                .status()?
                .success()
        );
        assert!(!pin_app_in(root.path(), &m, id, "Example", &[])?);
        assert!(!file.exists());
        fs::write(&file, "other entry")?;
        assert!(pin_app_in(root.path(), &m, id, "Example", &[]).is_err());
        assert_eq!(fs::read_to_string(&file)?, "other entry");
        Ok(())
    }

    #[test]
    fn main_pin_follows_machine_and_current_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let mut m = machine("0123456789abcdef", "studio");
        m.settings.windowed = true;
        let file = desktop_entry(base, &m);
        assert!(!desktop_pinned(base, &m));
        assert!(set_desktop(base, &m, false, true)?);
        assert!(desktop_pinned(base, &m));
        assert!(set_desktop(base, &m, false, true)?);
        assert!(
            Command::new("desktop-file-validate")
                .arg(&file)
                .status()?
                .success()
        );
        let text = fs::read_to_string(&file)?;
        assert!(text.contains("\nName=Desktop (Mac)\n"));
        assert!(text.contains("\nStartupWMClass=frostlight-desktop-0123456789abcdef\n"));
        let exe = desktop_exec(&home().join(".local/bin/frostlight"))?;
        assert!(text.contains(&format!(
            "\nExec={exe} desktop --machine id:0123456789abcdef\n"
        )));
        let other = machine("1123456789abcdef", "book");
        let mut saved = Machines {
            default: other.id.clone(),
            machines: vec![m.clone(), other.clone()],
        };
        sync(base, &saved, None, None)?;
        assert!(fs::read_to_string(&file)?.contains("Name=Desktop (studio)"));
        assert!(!desktop_entry(base, &other).exists());
        set_desktop(base, &other, true, true)?;
        saved.machines[0].host = "renamed".into();
        sync(base, &saved, None, None)?;
        assert!(fs::read_to_string(&file)?.contains("Name=Desktop (renamed)"));
        saved.machines.remove(0);
        sync(base, &saved, Some(&m), None)?;
        assert!(!file.exists());
        assert!(fs::read_to_string(desktop_entry(base, &other))?.contains("Name=Desktop (Mac)"));
        assert!(!set_desktop(base, &other, false, false)?);
        assert!(!desktop_entry(base, &other).exists());
        Ok(())
    }

    #[test]
    fn refuses_unowned_files_and_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let m = machine("0123456789abcdef", "studio");
        let file = desktop_entry(base, &m);
        fs::create_dir_all(file.parent().unwrap())?;
        let external = base.join("other");
        fs::write(&external, desktop_contents(&m, false)?)?;
        let unrelated = "X-Frostlight-Desktop=1123456789abcdef\n";
        fs::write(&file, unrelated)?;
        for link in [false, true] {
            if link {
                fs::remove_file(&file)?;
                symlink(&external, &file)?;
            }
            assert!(!desktop_pinned(base, &m));
            assert!(set_desktop(base, &m, true, true).is_err());
            assert!(set_desktop(base, &m, false, false).is_err());
            sync(base, &Machines::default(), Some(&m), None)?;
            assert_eq!(file.is_symlink(), link);
            assert_eq!(
                fs::read_to_string(&file)?,
                if link {
                    desktop_contents(&m, false)?
                } else {
                    unrelated.into()
                }
            );
        }
        fs::remove_file(external)?;
        assert!(set_desktop(base, &m, false, true).is_err());
        assert!(file.is_symlink());
        Ok(())
    }
}
