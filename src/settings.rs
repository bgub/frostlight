use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, env, fs, path::PathBuf};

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
pub fn config() -> PathBuf {
    xdg_home("XDG_CONFIG_HOME", ".config").join("frostlight/settings.json")
}
pub fn runtime_dir() -> Result<PathBuf> {
    if let Some(raw) = env::var_os("XDG_RUNTIME_DIR") {
        let root = PathBuf::from(raw);
        ensure!(root.is_absolute(), "Invalid XDG_RUNTIME_DIR");
        return Ok(root);
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let uid = unsafe { libc::geteuid() };
        // Prefer macOS's per-user 0700 TMPDIR when it fits within macOS sun_path
        // limits (leaving headroom for /frostlight/mXXXXXX/s plus OpenSSH's 17-byte
        // ControlPath suffix). Otherwise use a private 0700 directory under $HOME.
        // Never use a predictable name inside world-writable /private/tmp.
        if let Some(raw) = env::var_os("TMPDIR") {
            let candidate = PathBuf::from(raw);
            if candidate.is_absolute()
                && let Ok(canon) = candidate.canonicalize()
                && canon.as_os_str().len() + 40 < 104
                && let Ok(m) = canon.symlink_metadata()
                && m.is_dir()
                && m.uid() == uid
                && m.mode() & 0o077 == 0
            {
                return Ok(canon);
            }
        }
        let cache = xdg_home("XDG_CACHE_HOME", ".cache");
        fs::create_dir_all(&cache)?;
        let root = cache.join("frostlight-run");
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&root)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        let root = root.canonicalize()?;
        let m = root.symlink_metadata()?;
        ensure!(
            m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0,
            "Unsafe Frostlight runtime directory"
        );
        Ok(root)
    }
    #[cfg(not(target_os = "macos"))]
    {
        anyhow::bail!("Missing XDG_RUNTIME_DIR")
    }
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
    pub privacy: bool,
    pub quic: bool,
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
            privacy: false,
            quic: false,
        }
    }
}
#[test]
fn shortcut_profiles_survive_upgrade() -> anyhow::Result<()> {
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

use anyhow::{Context, Result, ensure};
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
    pub fn load_from(path: &std::path::Path) -> Result<Self> {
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
impl Machine {
    pub fn selector(&self) -> String {
        format!("id:{}", self.id)
    }
    pub fn pin_id(&self, bundle: &str) -> String {
        format!("beam-mac-{}-{bundle}", self.id)
    }
    #[allow(dead_code)]
    pub fn icon(&self, bundle: &str) -> PathBuf {
        PathBuf::from(format!("frostlight/icons/{}-{bundle}.png", self.id))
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
    assert!(!list.resolve(None)?.settings.privacy);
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

// Desktop entries decode string escapes before parsing quoted Exec arguments.
pub fn desktop_exec(exe: &std::path::Path) -> Result<String> {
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

impl Machine {
    pub fn desktop_command(&self, bundle: &str) -> Result<String> {
        ensure!(valid(bundle), "Invalid bundle");
        Ok(format!(
            "{} remote {bundle} --machine {}",
            desktop_exec(&home().join(".local/bin/frostlight"))?,
            self.selector()
        ))
    }
}

#[test]
fn desktop_escaping() -> Result<()> {
    assert_eq!(
        desktop_exec(std::path::Path::new("/home/A B%u/$USER"))?,
        r#""/home/A B%%u/\\$USER""#
    );
    assert!(desktop_exec(std::path::Path::new("/tmp/\nOther")).is_err());
    Ok(())
}

pub fn atomic_write(path: PathBuf, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("Missing destination directory")?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
}

impl Machine {
    pub fn mirror_id(&self, bundle: &str) -> String {
        format!("frostlight-mirror-{}-{bundle}", self.id)
    }
    pub fn mirror_icon(&self, bundle: &str) -> PathBuf {
        PathBuf::from(format!("frostlight/mirrors/{}.png", self.mirror_id(bundle)))
    }
    pub fn mirror_identity(
        &self,
        root: &std::path::Path,
        legacy: bool,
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
        let old = format!("beam-remote-{bundle}");
        if legacy && apps.join(format!("{old}.desktop")).is_file() {
            return Ok(old);
        }
        let id = self.mirror_id(bundle);
        if self.settings.privacy {
            return Ok(id);
        }
        ensure!(icon.starts_with(b"\x89PNG\r\n\x1a\n"), "No app icon");
        let png = root.join(self.mirror_icon(bundle));
        let name = app.replace(['\n', '\r', '\\'], " ");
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
