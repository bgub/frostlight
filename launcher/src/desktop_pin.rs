// A main display has a Wayland identity on Linux or a lightweight .app on macOS.
#[cfg(target_os = "linux")]
use crate::settings::desktop_exec;
use crate::settings::{Machine, Machines, home};
use anyhow::{Context, Result, ensure};
#[cfg(target_os = "linux")]
use std::io::Write;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[cfg(target_os = "macos")]
pub(crate) fn mac_apps_dir(base: &Path) -> PathBuf {
    if base == crate::settings::data() {
        home().join("Applications/Frostlight Apps")
    } else {
        base.join("Frostlight Apps")
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\r' | '\0' => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(target_os = "macos")]
pub(crate) fn safe_app_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | ':' | '\\' | '\0' | '\n' | '\r' => ' ',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        "Frostlight".into()
    } else {
        trimmed.into()
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn write_mac_app(
    dir: &Path,
    display_name: &str,
    bundle_id: &str,
    marker: &str,
    launch_args: &str,
    icon_png: Option<&[u8]>,
) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir)?;
    let app_name = format!("{}.app", safe_app_name(display_name));
    let dest = dir.join(&app_name);
    if dest.symlink_metadata().is_ok() {
        ensure!(
            is_frostlight_mac_app(&dest, marker),
            "Existing app bundle is not owned by frostlight"
        );
    }
    let stage = tempfile::Builder::new().prefix(".pin-").tempdir_in(dir)?;
    let bundle = stage.path().join(&app_name);
    let macos = bundle.join("Contents/MacOS");
    let resources = bundle.join("Contents/Resources");
    fs::create_dir_all(&macos)?;
    fs::create_dir_all(&resources)?;

    let mut has_icon = false;
    if let Some(png) = icon_png
        && png.starts_with(b"\x89PNG")
    {
        let png_path = resources.join("icon.png");
        fs::write(&png_path, png)?;
        let icns_path = resources.join("icon.icns");
        if std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "icns"])
            .arg(&png_path)
            .arg("--out")
            .arg(&icns_path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success() && icns_path.is_file())
        {
            has_icon = true;
        }
    }

    let icon_key = if has_icon {
        "  <key>CFBundleIconFile</key>\n  <string>icon.icns</string>\n"
    } else {
        ""
    };
    let escaped_name = xml_escape(display_name);
    let escaped_id = xml_escape(bundle_id);
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>CFBundleDevelopmentRegion</key>\n  <string>en</string>\n  <key>CFBundleDisplayName</key>\n  <string>{escaped_name}</string>\n  <key>CFBundleExecutable</key>\n  <string>launch</string>\n  <key>CFBundleIdentifier</key>\n  <string>{escaped_id}</string>\n  <key>CFBundleName</key>\n  <string>{escaped_name}</string>\n  <key>CFBundlePackageType</key>\n  <string>APPL</string>\n  <key>CFBundleVersion</key>\n  <string>1</string>\n  <key>LSUIElement</key>\n  <true/>\n{icon_key}</dict>\n</plist>\n"
    );
    fs::write(bundle.join("Contents/Info.plist"), plist)?;
    fs::write(resources.join("frostlight-pin"), marker)?;
    let script = format!(
        "#!/bin/sh\nexport PATH=\"/opt/homebrew/bin:/usr/local/bin:$PATH\"\nexec \"$HOME/.local/bin/frostlight\" {launch_args}\n"
    );
    let launch = macos.join("launch");
    fs::write(&launch, script)?;
    fs::set_permissions(&launch, fs::Permissions::from_mode(0o755))?;

    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::rename(&bundle, &dest)?;
    Ok(dest)
}

#[cfg(target_os = "macos")]
pub(crate) fn is_frostlight_mac_app(path: &Path, marker_prefix: &str) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    let marker = path.join("Contents/Resources/frostlight-pin");
    marker.symlink_metadata().is_ok_and(|m| m.is_file())
        && fs::read_to_string(marker).is_ok_and(|s| s.starts_with(marker_prefix))
}

#[cfg(target_os = "macos")]
pub(crate) fn find_mac_pin(dir: &Path, marker: &str) -> Option<PathBuf> {
    for item in fs::read_dir(dir).ok()?.flatten() {
        let path = item.path();
        if path.extension().is_some_and(|e| e == "app") && is_frostlight_mac_app(&path, marker) {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn entry(base: &Path, m: &Machine) -> PathBuf {
    base.join("applications")
        .join(format!("frostlight-desktop-{}.desktop", m.id))
}

#[cfg(target_os = "linux")]
pub fn pinned(base: &Path, m: &Machine) -> bool {
    let path = entry(base, m);
    let marker = format!("X-Frostlight-Desktop={}", m.id);
    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
        && fs::read_to_string(path).is_ok_and(|s| s.lines().any(|line| line == marker))
}

#[cfg(target_os = "macos")]
pub fn pinned(base: &Path, m: &Machine) -> bool {
    let marker = format!("desktop:{}\n", m.id);
    find_mac_pin(&mac_apps_dir(base), &marker).is_some()
}

#[cfg(target_os = "linux")]
fn contents(m: &Machine, multiple: bool) -> Result<String> {
    let label = if multiple { &m.host } else { "Mac" };
    let exe = desktop_exec(&home().join(".local/bin/frostlight"))?;
    // Leave windowed mode and privacy unset so the viewer reads today's defaults.
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Desktop ({label})\nComment=Mirror the main display of {} with frostlight\nExec={exe} desktop --machine {}\nIcon=computer\nStartupWMClass=frostlight-desktop-{}\nCategories=Network;RemoteAccess;\nKeywords=Mac;Desktop;Screen;Share;Remote;Frostlight;\nX-Frostlight-Desktop={}\n",
        m.host,
        m.selector(),
        m.id,
        m.id
    ))
}

#[cfg(target_os = "linux")]
pub fn set(base: &Path, m: &Machine, multiple: bool, enabled: bool) -> Result<bool> {
    let path = entry(base, m);
    if !enabled {
        ensure!(pinned(base, m), "Not a frostlight desktop shortcut");
        fs::remove_file(path)?;
        return Ok(false);
    }
    let text = contents(m, multiple)?;
    if pinned(base, m) {
        if fs::read_to_string(&path)? != text {
            crate::settings::atomic_write(path, text.as_bytes())?;
        }
    } else {
        // Refuse collisions, including dangling symlinks and concurrent creates.
        let dir = path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(text.as_bytes())?;
        tmp.persist_noclobber(path)
            .context("Cannot create desktop shortcut")?;
    }
    Ok(true)
}

#[cfg(target_os = "macos")]
pub fn set(base: &Path, m: &Machine, multiple: bool, enabled: bool) -> Result<bool> {
    let dir = mac_apps_dir(base);
    let marker = format!("desktop:{}\n", m.id);
    let existing = find_mac_pin(&dir, &marker);
    if !enabled {
        let path = existing.context("Not a frostlight desktop shortcut")?;
        fs::remove_dir_all(path)?;
        return Ok(false);
    }
    let label = if multiple { &m.host } else { "Mac" };
    let name = format!("Desktop ({label})");
    let expected = dir.join(format!("{}.app", safe_app_name(&name)));
    if let Some(old) = existing
        && old != expected
    {
        fs::remove_dir_all(old)?;
    }
    write_mac_app(
        &dir,
        &name,
        &format!("com.bgub.frostlight.desktop.{}", m.id),
        &marker,
        &format!("desktop --machine {}", m.selector()),
        None,
    )?;
    Ok(true)
}

// Adding a second Mac or returning to one changes the visible pin names.
pub fn sync(base: &Path, saved: &Machines, removed: Option<&Machine>) -> Result<()> {
    if let Some(m) = removed
        && pinned(base, m)
    {
        set(base, m, false, false)?;
    }
    for m in &saved.machines {
        if pinned(base, m) {
            set(base, m, saved.machines.len() > 1, true)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::{os::unix::fs::symlink, process::Command};

    fn machine(id: &str, host: &str) -> Machine {
        Machine {
            id: id.into(),
            host: host.into(),
            ..Default::default()
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn main_pin_follows_machine_and_current_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let mut m = machine("0123456789abcdef", "studio");
        m.settings.privacy = true;
        m.settings.windowed = true;
        let file = entry(base, &m);
        assert!(!pinned(base, &m));
        assert!(set(base, &m, false, true)?);
        assert!(pinned(base, &m));
        assert!(set(base, &m, false, true)?);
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
        sync(base, &saved, None)?;
        assert!(fs::read_to_string(&file)?.contains("Name=Desktop (studio)"));
        assert!(!entry(base, &other).exists());
        set(base, &other, true, true)?;
        saved.machines[0].host = "renamed".into();
        sync(base, &saved, None)?;
        assert!(fs::read_to_string(&file)?.contains("Name=Desktop (renamed)"));
        saved.machines.remove(0);
        sync(base, &saved, Some(&m))?;
        assert!(!file.exists());
        assert!(fs::read_to_string(entry(base, &other))?.contains("Name=Desktop (Mac)"));
        assert!(!set(base, &other, false, false)?);
        assert!(!entry(base, &other).exists());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_unowned_files_and_links() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let m = machine("0123456789abcdef", "studio");
        let file = entry(base, &m);
        fs::create_dir_all(file.parent().unwrap())?;
        let external = base.join("other");
        fs::write(&external, contents(&m, false)?)?;
        let unrelated = "X-Frostlight-Desktop=1123456789abcdef\n";
        fs::write(&file, unrelated)?;
        for link in [false, true] {
            if link {
                fs::remove_file(&file)?;
                symlink(&external, &file)?;
            }
            assert!(!pinned(base, &m));
            assert!(set(base, &m, true, true).is_err());
            assert!(set(base, &m, false, false).is_err());
            sync(base, &Machines::default(), Some(&m))?;
            assert_eq!(file.is_symlink(), link);
            assert_eq!(
                fs::read_to_string(&file)?,
                if link {
                    contents(&m, false)?
                } else {
                    unrelated.into()
                }
            );
        }
        fs::remove_file(external)?;
        assert!(set(base, &m, false, true).is_err());
        assert!(file.is_symlink());
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_desktop_pin_round_trip_and_sync() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path();
        let m = machine("0123456789abcdef", "studio");
        assert!(!pinned(base, &m));
        assert!(set(base, &m, false, true)?);
        assert!(pinned(base, &m));
        let single = mac_apps_dir(base).join("Desktop (Mac).app");
        assert!(single.is_dir());
        let launch = fs::read_to_string(single.join("Contents/MacOS/launch"))?;
        assert!(launch.contains("desktop --machine id:0123456789abcdef"));

        let second = machine("fedcba9876543210", "book");
        let two = Machines {
            default: m.id.clone(),
            machines: vec![m.clone(), second.clone()],
        };
        sync(base, &two, None)?;
        assert!(!single.exists());
        assert!(mac_apps_dir(base).join("Desktop (studio).app").is_dir());

        sync(base, &Machines::default(), Some(&m))?;
        assert!(!pinned(base, &m));
        Ok(())
    }
}
