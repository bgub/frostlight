use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn valid(b: &str) -> bool {
    !b.is_empty()
        && b.len() < 180
        && b.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && !b.starts_with(['.', '-'])
}

pub fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap())
}

fn xdg_home(variable: &str, fallback: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

pub fn data() -> PathBuf {
    xdg_home("XDG_DATA_HOME", ".local/share")
}

pub fn cache() -> PathBuf {
    xdg_home("XDG_CACHE_HOME", ".cache")
}

pub fn config() -> PathBuf {
    xdg_home("XDG_CONFIG_HOME", ".config").join("frostlight/settings.json")
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub favorites: BTreeSet<String>,
    pub mbps: u32,
    pub cursor: u32,
    pub muted: bool,
    pub keyboard: bool,
    pub omarchy_shortcuts: bool,
    pub capture_shortcuts: bool,
    pub resize: bool,
    pub windowed: bool,
    pub view_only: bool,
    pub previews: bool,
    pub clipboard: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unlock_command: Option<Vec<String>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            favorites: BTreeSet::new(),
            mbps: 20,
            cursor: 80,
            muted: false,
            keyboard: false,
            omarchy_shortcuts: false,
            capture_shortcuts: false,
            resize: true,
            windowed: false,
            view_only: false,
            previews: true,
            clipboard: true,
            unlock_command: None,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub host: String,
    #[serde(default)]
    pub settings: Settings,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machines {
    pub default: String,
    pub machines: Vec<Machine>,
}

impl Machines {
    pub fn path() -> PathBuf {
        config().with_file_name("machines.json")
    }
    pub fn load() -> Result<Self> {
        Self::load_from(&Self::path())
    }
    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = match fs::read(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let list: Self = serde_json::from_slice(&raw).context("Invalid machines.json")?;
        list.validate()?;
        Ok(list)
    }
    pub fn validate(&self) -> Result<()> {
        let mut ids = BTreeSet::new();
        let mut hosts = BTreeSet::new();
        for m in &self.machines {
            ensure!(
                m.id.len() == 16
                    && m.id.bytes().all(|c| c.is_ascii_hexdigit())
                    && ids.insert(&m.id),
                "Invalid or duplicate machine ID"
            );
            ensure!(
                crate::connection::destination(&m.host),
                "Enter an SSH alias, hostname or user@host"
            );
            ensure!(hosts.insert(&m.host), "This Mac is already saved");
            ensure!(
                (1..=100).contains(&m.settings.mbps) && (40..=150).contains(&m.settings.cursor),
                "Invalid stream settings"
            );
        }
        ensure!(
            ids.contains(&self.default) || (ids.is_empty() && self.default.is_empty()),
            "Invalid default Mac"
        );
        Ok(())
    }
    pub fn by_id(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.id == id)
    }
    // A saved ID alone must never route a stale IPC request to a new host.
    pub fn matching(&self, id: &str, host: &str) -> Option<&Machine> {
        self.by_id(id).filter(|m| m.host == host)
    }
    pub fn resolve(&self, selector: Option<&str>) -> Result<&Machine> {
        match selector {
            None => self.by_id(&self.default),
            Some(s) => match s.strip_prefix("id:") {
                Some(id) => self.by_id(id),
                None => self.machines.iter().find(|m| m.host == s),
            },
        }
        .context("Mac not configured. Open frostlight → Machines to add it.")
    }
}

pub fn machine_args(args: impl Iterator<Item = String>) -> Result<(Option<String>, Vec<String>)> {
    let mut args = args;
    let mut selector = None;
    let mut rest = vec![];
    while let Some(arg) = args.next() {
        if arg == "--machine" {
            ensure!(selector.is_none(), "Duplicate --machine");
            selector = Some(args.next().context("Expected --machine HOST")?);
        } else {
            rest.push(arg)
        }
    }
    Ok((selector, rest))
}

// Desktop entries decode string escapes before parsing quoted Exec arguments.
pub fn desktop_exec(exe: &Path) -> Result<String> {
    let path = exe.to_str().context("Invalid launcher path")?;
    ensure!(!path.contains(['\n', '\r']), "Invalid launcher path");
    let mut value = String::from("\"");
    for ch in path.chars() {
        match ch {
            '\\' => value.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                value.push_str(r"\\");
                value.push(ch);
            }
            '%' => value.push_str("%%"),
            _ => value.push(ch),
        }
    }
    value.push('"');
    Ok(value)
}

pub fn desktop_name(raw: &str) -> String {
    raw.replace(['\n', '\r', '\\'], " ")
}

fn write_temp(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let parent = path.parent().context("Missing destination directory")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    Ok(tmp)
}

pub fn atomic_write(path: PathBuf, bytes: &[u8]) -> Result<()> {
    write_temp(&path, bytes)?.persist(path)?;
    Ok(())
}

pub fn atomic_write_new(path: PathBuf, bytes: &[u8]) -> Result<()> {
    write_temp(&path, bytes)?.persist_noclobber(path)?;
    Ok(())
}

impl Machine {
    pub fn selector(&self) -> String {
        format!("id:{}", self.id)
    }
    pub fn pin_id(&self, bundle: &str) -> String {
        format!("beam-mac-{}-{bundle}", self.id)
    }
    pub fn icon(&self, bundle: &str) -> PathBuf {
        PathBuf::from(format!("frostlight/icons/{}-{bundle}.png", self.id))
    }
    pub fn desktop_command(&self, bundle: &str) -> Result<String> {
        ensure!(valid(bundle), "Invalid bundle");
        Ok(format!(
            "{} remote {bundle} --machine {}",
            desktop_exec(&home().join(".local/bin/frostlight"))?,
            self.selector()
        ))
    }
    pub fn mirror_id(&self, bundle: &str) -> String {
        format!("frostlight-mirror-{}-{bundle}", self.id)
    }
    pub fn mirror_icon(&self, bundle: &str) -> PathBuf {
        PathBuf::from(format!("frostlight/mirrors/{}.png", self.mirror_id(bundle)))
    }
    pub fn mirror_identity(
        &self,
        root: &Path,
        bundle: &str,
        app: &str,
        icon: &[u8],
    ) -> Result<String> {
        ensure!(valid(bundle), "Invalid bundle");
        let apps = root.join("applications");
        let pinned = self.pin_id(bundle);
        if apps.join(format!("{pinned}.desktop")).is_file() {
            return Ok(pinned);
        }
        let id = self.mirror_id(bundle);
        ensure!(icon.starts_with(b"\x89PNG\r\n\x1a\n"), "No app icon");
        let png = root.join(self.mirror_icon(bundle));
        let name = desktop_name(app);
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName={name} ({})\nNoDisplay=true\nExec={}\nIcon={}\nStartupWMClass={id}\n",
            self.host,
            self.desktop_command(bundle)?,
            png.display()
        );
        let file = apps.join(format!("{id}.desktop"));
        if let Ok(previous) = fs::read_to_string(&file) {
            ensure!(
                previous.contains("\nNoDisplay=true\n")
                    && previous.contains(&format!("\nStartupWMClass={id}\n")),
                "Existing entry is not a frostlight mirror"
            );
        }
        for (path, bytes) in [(png, icon), (file, desktop.as_bytes())] {
            if fs::read(&path).ok().as_deref() != Some(bytes) {
                atomic_write(path, bytes)?;
            }
        }
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_profiles_survive_upgrade() -> Result<()> {
        assert!(!Settings::default().omarchy_shortcuts);
        for (json, enabled) in [
            ("{}", false),
            (r#"{"omarchy_shortcuts":false}"#, false),
            (r#"{"omarchy_shortcuts":true}"#, true),
        ] {
            let settings: Settings = serde_json::from_str(json)?;
            assert_eq!(settings.omarchy_shortcuts, enabled);
            let saved = serde_json::to_vec(&settings)?;
            assert_eq!(
                serde_json::from_slice::<Settings>(&saved)?.omarchy_shortcuts,
                enabled
            );
        }
        Ok(())
    }

    #[test]
    fn bundle_names() {
        assert!(valid("com.apple.MobileSMS"));
        for bad in ["../x", "-option", "a;open", "a b", "\n", "a%U"] {
            assert!(!valid(bad));
        }
    }

    #[test]
    fn routing_survives_edits_and_default_changes() -> Result<()> {
        let mut list: Machines = serde_json::from_str(
            r#"{"default":"0123456789abcdef","machines":[{"id":"0123456789abcdef","host":"studio","settings":{"mbps":12}},{"id":"0000000000000000","host":"user@laptop"}]}"#,
        )?;
        list.validate()?;
        let (selector, args) = machine_args(
            ["remote", "a.b", "--machine", "user@laptop"]
                .into_iter()
                .map(String::from),
        )?;
        assert_eq!(args, ["remote", "a.b"]);
        let selected = list.resolve(selector.as_deref())?;
        let stable = selected.selector();
        assert_ne!(list.resolve(None)?.pin_id("a.b"), selected.pin_id("a.b"));
        assert_eq!(list.resolve(None)?.settings.mbps, 12);
        list.default = selected.id.clone();
        list.machines[1].host = "renamed".into();
        assert!(list.matching(&list.default, "user@laptop").is_none());
        assert!(list.matching(&list.default, "renamed").is_some());
        assert_eq!(list.resolve(Some(&stable))?.host, "renamed");
        assert_eq!(list.resolve(None)?.settings.mbps, 20);
        assert!(list.resolve(Some("user@laptop")).is_err());
        list.machines[1].host = "studio".into();
        assert!(list.validate().is_err());
        list.machines[1].host = "-oBad".into();
        assert!(list.validate().is_err());
        Ok(())
    }

    #[test]
    fn desktop_escaping() -> Result<()> {
        assert_eq!(
            desktop_exec(Path::new("/home/A B%u/$USER"))?,
            r#""/home/A B%%u/\\$USER""#
        );
        assert!(desktop_exec(Path::new("/tmp/\nOther")).is_err());
        Ok(())
    }
}
