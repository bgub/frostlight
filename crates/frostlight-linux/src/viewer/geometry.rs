// Viewer sizes are logical SDL units. Stream sizes and Mac resize requests are pixels.
use super::Options;
use crate::{protocol::Size, settings};
use anyhow::Result;
use std::{fs, path::PathBuf};

pub(super) fn fit_within(Size(w, h): Size, Size(x, y): Size) -> Size {
    if x <= 0 || y <= 0 || (w <= x && h <= y) {
        return Size(w, h);
    }
    let scale = (x as f64 / w as f64).min(y as f64 / h as f64);
    Size(
        (w as f64 * scale).round() as i32,
        (h as f64 * scale).round() as i32,
    )
}

pub(super) struct Geometry {
    path: PathBuf,
    last: Option<Size>,
}

impl Geometry {
    pub fn for_app(o: &Options) -> Option<Self> {
        if o.bench {
            return None;
        }
        Self::load(
            settings::cache().join("frostlight/windows"),
            &o.machine.id,
            &o.target.window()?.bundle,
        )
    }

    fn load(root: PathBuf, machine: &str, bundle: &str) -> Option<Self> {
        if !settings::valid(machine) || !settings::valid(bundle) {
            return None;
        }
        let path = root.join(machine).join(bundle);
        let last = fs::read_to_string(&path)
            .ok()
            .and_then(|s| {
                let (w, h) = s.trim().split_once(' ')?;
                Some(Size(w.parse().ok()?, h.parse().ok()?))
            })
            .filter(valid);
        Some(Self { path, last })
    }

    pub fn initial(&self, default: Size, bounds: Size) -> Size {
        fit_within(self.last.unwrap_or(default), bounds)
    }

    pub fn remember(&mut self, size: Size) -> Result<()> {
        if !valid(&size) || self.last == Some(size) {
            return Ok(());
        }
        settings::atomic_write(self.path.clone(), format!("{} {}\n", size.0, size.1).as_bytes())?;
        self.last = Some(size);
        Ok(())
    }
}

fn valid(Size(w, h): &Size) -> bool {
    (160..=8192).contains(w) && (100..=8192).contains(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_logical_sizes_per_machine_and_bundle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let load = |id, app| Geometry::load(dir.path().into(), id, app);
        let open = || load("mini", "org.example.Mail").unwrap();
        let mut g = open();
        assert_eq!(g.last, None);
        let default = Size(800, 1000);
        assert_eq!(g.initial(default, Size(1024, 768)), Size(614, 768));
        g.remember(Size(1777, 1111))?;
        g.remember(Size(0, 0))?;
        assert_eq!(open().initial(default, Size(1920, 1200)), Size(1777, 1111));
        assert_eq!(load("other", "org.example.Mail").unwrap().last, None);
        assert_eq!(load("mini", "org.example.Editor").unwrap().last, None);
        assert!(load("mini", "../bad").is_none());
        g.remember(Size(1600, 1000))?;
        assert_eq!(open().initial(default, Size(1024, 768)), Size(1024, 640));
        assert_eq!(open().initial(default, Size(1920, 750)), Size(1200, 750));
        for bad in ["broken", "-1 0", "2147483647 900"] {
            fs::write(&g.path, bad)?;
            assert_eq!(open().last, None);
        }
        Ok(())
    }
}
