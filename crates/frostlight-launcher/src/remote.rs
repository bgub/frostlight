use crate::settings::{Machine, home, valid};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::{Image, ImageFormat};
use serde::Deserialize;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

fn icon<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Arc<Image>>, D::Error> {
    let raw = String::deserialize(d)?;
    Ok(STANDARD
        .decode(raw)
        .ok()
        .map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Png, bytes))))
}

#[derive(Deserialize)]
pub struct ApplicationInfo {
    pub name: String,
    #[serde(deserialize_with = "icon")]
    pub icon: Option<Arc<Image>>,
    pub running: bool,
    #[serde(skip)]
    pub windows: Vec<usize>,
}

#[derive(Clone, Deserialize, PartialEq)]
pub struct RemoteWindow {
    pub id: u32,
    pub pid: i32,
    pub bundle: String,
    pub title: String,
}

#[derive(Default, Deserialize)]
pub struct Catalog {
    pub apps: HashMap<String, ApplicationInfo>,
    pub windows: Vec<RemoteWindow>,
}

pub fn catalog(m: &Machine) -> Result<Catalog> {
    parse_catalog(&m.query("catalog")?)
}

fn parse_catalog(bytes: &[u8]) -> Result<Catalog> {
    let mut catalog: Catalog =
        serde_json::from_slice(bytes).context("Could not read the Mac app list")?;
    catalog.apps.retain(|b, _| valid(b));
    catalog
        .windows
        .retain(|w| w.id > 0 && w.pid > 0 && catalog.apps.contains_key(&w.bundle));
    // Preserve host order for both the Windows list and the first app preview.
    for (i, w) in catalog.windows.iter().enumerate() {
        catalog.apps.get_mut(&w.bundle).unwrap().windows.push(i);
    }
    Ok(catalog)
}

pub fn preview(m: &Machine, w: &RemoteWindow) -> Result<Vec<u8>> {
    let data = m.query(&format!("preview {} {}", w.id, w.pid))?;
    ensure!(data.starts_with(b"\x89PNG"), "Preview unavailable");
    Ok(data)
}

pub fn status(m: &Machine) -> Result<String> {
    let start = std::time::Instant::now();
    let bytes = m.query("status")?;
    permissions(std::str::from_utf8(&bytes)?, start.elapsed())
}

fn permissions(raw: &str, elapsed: Duration) -> Result<String> {
    let mut fields = raw.split_whitespace();
    let mut flag = |key: &str| match fields.next().and_then(|s| s.strip_prefix(key)) {
        Some("1") => Ok("on"),
        Some("0") => Ok("off"),
        _ => bail!("Unexpected frostlight status"),
    };
    Ok(format!(
        "{} ms · Capture {}\nInput {} · Accessibility {}",
        elapsed.as_millis(),
        flag("capture=")?,
        flag("input=")?,
        flag("AX=")?
    ))
}

impl Catalog {
    pub fn target<'a>(&self, bundle: &'a str) -> Option<crate::LaunchTarget<'a>> {
        use crate::LaunchTarget::*;
        Some(match self.apps.get(bundle)?.windows.as_slice() {
            [] => Mirror(bundle),
            &[index] => self.windows[index].target(),
            _ => Choose(bundle),
        })
    }
}

impl RemoteWindow {
    pub fn target(&self) -> crate::LaunchTarget<'static> {
        crate::LaunchTarget::Window {
            id: self.id,
            pid: self.pid,
        }
    }
}

pub fn connect(machine: &Machine, intent: crate::LaunchIntent) -> Result<()> {
    Command::new(home().join(".local/bin/frostlight"))
        .args(intent.args(machine))
        // A palette token belongs to the palette, not a later user action.
        .env_remove("XDG_ACTIVATION_TOKEN")
        .env_remove("DESKTOP_STARTUP_ID")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_permissions() -> Result<()> {
        let line = permissions("capture=1 input=0 AX=1\n", Duration::from_millis(37))?;
        for text in ["37 ms", "Capture on", "Input off", "Accessibility on"] {
            assert!(line.contains(text))
        }
        assert!(permissions("capture=0 input=garbage AX=1", Duration::ZERO).is_err());
        Ok(())
    }

    #[test]
    fn catalog_groups_only_shareable_windows_in_host_order() -> Result<()> {
        let catalog = parse_catalog(
            br#"{
      "apps":{"org.Cold":{"name":"Cold","running":false,"icon":""},"org.Mail":{"name":"Mail","running":true,"icon":"%%"},
              "org.Chat":{"name":"Chat","running":true,"icon":"iVBORw0KGgo="}},
      "windows":[{"id":1,"pid":2,"bundle":"org.Mail","title":"First"},
                 {"id":2,"pid":0,"bundle":"org.Mail","title":"Invalid"},
                 {"id":3,"pid":3,"bundle":"org.Chat","title":"Chat"},
                 {"id":4,"pid":4,"bundle":"unknown","title":"Missing"},
                 {"id":5,"pid":2,"bundle":"org.Mail","title":"Last"}]
    }"#,
        )?;
        use crate::LaunchTarget::*;
        assert_eq!(catalog.target("org.Cold"), Some(Mirror("org.Cold")));
        assert_eq!(catalog.target("org.Chat"), Some(Window { id: 3, pid: 3 }));
        assert_eq!(catalog.target("org.Mail"), Some(Choose("org.Mail")));
        assert_eq!(catalog.target("org.Unknown"), None);
        let mail = &catalog.apps["org.Mail"];
        assert!(mail.icon.is_none());
        assert!(catalog.apps["org.Chat"].icon.is_some());
        assert_eq!(mail.windows, [0, 2]);
        assert_eq!(catalog.windows[mail.windows[1]].id, 5);
        Ok(())
    }
}
