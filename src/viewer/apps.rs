use crate::settings::{Machine, data};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fs,
    io::{BufRead, Read},
    path::Path,
};

#[derive(Debug)]
pub(super) struct Window {
    pub id: u32,
    pub pid: i32,
    pub app: String,
    pub title: String,
    pub bundle: String,
    pub icon: Vec<u8>,
}
impl Window {
    pub fn label(&self) -> String {
        if self.app == self.title {
            self.app.clone()
        } else {
            format!("{} — {}", self.app, self.title)
        }
    }
    pub fn identity(&self, m: &Machine, legacy: bool) -> Result<String> {
        self.install(&data(), m, legacy)
    }
    fn install(&self, root: &Path, m: &Machine, legacy: bool) -> Result<String> {
        m.mirror_identity(root, legacy, &self.bundle, &self.app, &self.icon)
    }
    fn parse(line: &str) -> Result<Self> {
        let fields: Vec<_> = line.splitn(7, '\t').collect();
        let (bundle, icon, id, pid, app, title) = match *fields.as_slice() {
            [bundle, icon, id, pid, app, title] => (bundle, icon, id, pid, app, title),
            [id, pid, app, title] => ("", "", id, pid, app, title),
            _ => anyhow::bail!("Invalid window entry"),
        };
        let id = id.parse()?;
        let pid = pid.parse()?;
        ensure!(
            id > 0 && pid > 0 && !app.is_empty() && !title.is_empty() && !line.contains('\0'),
            "Invalid window entry"
        );
        Ok(Self {
            id,
            pid,
            app: app.into(),
            title: title.into(),
            bundle: bundle.into(),
            icon: STANDARD.decode(icon).unwrap_or_default(),
        })
    }
}

pub(super) fn resolve(
    m: &Machine,
    legacy: bool,
    bundle: &str,
    reader: &mut impl BufRead,
) -> Result<Option<Window>> {
    let mut response = String::new();
    let len = reader.take(16384).read_line(&mut response)?;
    if len < 16384 && !response.ends_with('\n') {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof))
            .context("Could not resolve Mac app");
    }
    let line = response
        .strip_suffix('\n')
        .context("Could not resolve Mac app")?;
    if line == "CHOOSE" {
        return Ok(None);
    }
    let row = line
        .strip_prefix("TARGET\t")
        .with_context(|| line.to_owned())?;
    let mut window = Window::parse(row)?;
    ensure!(
        window.bundle.is_empty() || window.bundle == bundle,
        "Unexpected app identifier"
    );
    window.icon = fs::read(data().join(if legacy {
        format!("frostlight/icons/{bundle}.png").into()
    } else {
        let icon = m.icon(bundle);
        if data().join(&icon).is_file() {
            icon
        } else {
            m.mirror_icon(bundle)
        }
    }))
    .unwrap_or_default();
    window.bundle = bundle.to_owned();
    Ok(Some(window))
}

pub(super) fn windows(m: &Machine) -> Result<Vec<Window>> {
    let bytes = m.query("targets")?;
    let text = std::str::from_utf8(&bytes)?;
    text.lines().map(Window::parse).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_identity() -> Result<()> {
        let m = Machine {
            id: "1234567890abcdef".into(),
            host: "studio".into(),
            ..Default::default()
        };
        let dir = tempfile::tempdir()?;
        let mut window = Window::parse("org.example.App\tiVBORw0KGgo=\t55\t12\tExample\tHome")?;
        assert_eq!(
            window.install(dir.path(), &m, true)?,
            "frostlight-mirror-1234567890abcdef-org.example.App"
        );
        let private = tempfile::tempdir()?;
        let mut protected = m.clone();
        protected.settings.privacy = true;
        assert_eq!(
            window.install(private.path(), &protected, true)?,
            protected.mirror_id(&window.bundle)
        );
        assert_eq!(fs::read_dir(private.path())?.count(), 0);
        let apps = dir.path().join("applications");
        let file = apps.join("frostlight-mirror-1234567890abcdef-org.example.App.desktop");
        #[cfg(target_os = "linux")]
        assert!(
            std::process::Command::new("desktop-file-validate")
                .arg(&file)
                .status()?
                .success()
        );
        #[cfg(not(target_os = "linux"))]
        assert!(file.is_file());
        fs::write(apps.join("beam-remote-org.example.App.desktop"), "")?;
        assert_eq!(
            window.install(dir.path(), &m, true)?,
            "beam-remote-org.example.App"
        );
        window.bundle = "../other".into();
        assert!(window.install(dir.path(), &m, true).is_err());
        Ok(())
    }
    #[test]
    fn listing() {
        let w = Window::parse("55\t12\tFinder\tHome").unwrap();
        assert_eq!((w.id, w.pid), (55, 12));
        assert_eq!(w.label(), "Finder — Home");
        for bad in [
            "0\t0\ta\tb",
            "-1\t1\ta\tb",
            "x\t2\ta\tb",
            "1\t2\tmissing",
            "1\t2\tbad\0app\ttitle",
            "1\t2\ta\tb\textra",
        ] {
            assert!(Window::parse(bad).is_err());
        }
    }
    #[test]
    fn interrupted_resolution_is_a_transport_error() {
        for partial in ["", "TARGET\t12\t34\tMail\tIn"] {
            let err = resolve(
                &Machine::default(),
                false,
                "org.Mail",
                &mut partial.as_bytes(),
            )
            .unwrap_err();
            assert_eq!(
                err.downcast_ref::<std::io::Error>().unwrap().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
        }
        let wrong = "TARGET\torg.Other\t\t12\t34\tMail\tInbox\n";
        assert!(
            resolve(
                &Machine::default(),
                false,
                "org.Mail",
                &mut wrong.as_bytes()
            )
            .is_err()
        );
    }
}
