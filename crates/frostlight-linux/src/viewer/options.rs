use super::{
    apps::{self, Window},
    picker,
    stream::ChildWindow,
};
use crate::connection::{LaunchIntent, LaunchTarget};
use crate::protocol::Size;
use crate::settings::{Machine, Machines, machine_args, valid};
use anyhow::{Context, Result, bail, ensure};

#[derive(Default)]
pub(super) enum Target {
    #[default]
    Desktop,
    Pinned(String),
    Window(Window),
}

impl Target {
    pub(super) fn app_id(&self, m: &Machine) -> String {
        match self {
            Self::Desktop => format!("frostlight-desktop-{}", m.id),
            Self::Pinned(bundle) => {
                let apps = crate::settings::data().join("applications");
                let pin = m.pin_id(bundle);
                let mirror = m.mirror_id(bundle);
                if !apps.join(format!("{pin}.desktop")).is_file()
                    && apps.join(format!("{mirror}.desktop")).is_file()
                {
                    mirror
                } else {
                    pin
                }
            }
            Self::Window(window) => window
                .identity(m)
                .unwrap_or_else(|_| format!("frostlight-window-{}-{}", m.id, window.id)),
        }
    }

    pub(super) fn window(&self) -> Option<&Window> {
        match self {
            Self::Window(w) => Some(w),
            _ => None,
        }
    }
}

#[derive(Default)]
struct WindowFlags {
    owner: Option<i32>,
    app: Option<String>,
    title: Option<String>,
}

#[derive(Default)]
pub(super) struct Options {
    pub(super) machine: Machine,
    pub(super) target: Target,
    pub(super) companion: bool,
    pub(super) floating: bool,
    virtual_display: bool,
    pub(super) bench: bool,
    pattern: bool,
    size: Option<Size>,
}
impl Options {
    pub(super) fn unlock_command(&self) -> Option<std::process::Command> {
        if self.machine.settings.view_only || self.bench {
            return None;
        }
        let argv = self.machine.settings.unlock_command.as_deref()?;
        let (program, args) = argv.split_first()?;
        if program.is_empty() {
            return None;
        }
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        Some(cmd)
    }
    pub(super) fn quic(&self) -> bool {
        std::env::var("FROSTLIGHT_TRANSPORT").as_deref() != Ok("ssh")
    }
    pub(super) fn uses_main_display(&self) -> bool {
        matches!(self.target, Target::Desktop) && !self.virtual_display && !self.bench
    }
    pub(super) fn launcher_args(&self, bundle: &str) -> Vec<String> {
        LaunchIntent {
            target: LaunchTarget::Choose(bundle),
        }
        .args(&self.machine)
    }
    pub(super) fn companion_command(&self, child: &ChildWindow) -> Result<std::process::Command> {
        let exe = std::env::current_exe().context("Could not locate frostlight binary")?;
        let mut cmd = std::process::Command::new(exe);
        let selector = self.machine.selector();
        cmd.args([
            "--machine",
            &selector,
            "window",
            &child.id.to_string(),
            "--owner",
            &child.pid.to_string(),
            "--companion",
            "--app",
            &child.app,
            "--title",
            &child.title,
            "--mbps",
            &self.machine.settings.mbps.to_string(),
        ]);
        if child.floating {
            cmd.arg("--floating");
        }
        if self.machine.settings.view_only {
            cmd.arg("--view-only");
        }
        if !self.machine.settings.clipboard {
            cmd.arg("--no-clipboard");
        }
        if self.machine.settings.muted {
            cmd.arg("--mute");
        }
        Ok(cmd)
    }
    fn flags(mut self, mut args: impl Iterator<Item = String>) -> Result<(Self, WindowFlags)> {
        let mut extra = WindowFlags::default();
        let settings = &mut self.machine.settings;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--no-resize" => settings.resize = false,
                "--no-clipboard" => settings.clipboard = false,
                "--view-only" => settings.view_only = true,
                "--owner" => extra.owner = Some(args.next().context("Missing PID")?.parse()?),
                "--companion" => self.companion = true,
                "--floating" => self.floating = true,
                "--app" => extra.app = Some(args.next().context("Missing app name")?),
                "--title" => extra.title = Some(args.next().context("Missing title")?),
                "--keyboard" => settings.keyboard = true,
                "--cursor-percent" => {
                    let pct = args.next().context("Missing cursor size")?.parse()?;
                    ensure!((40..=150).contains(&pct), "Expected 40–150 percent");
                    settings.cursor = pct;
                }
                "--mute" => settings.muted = true,
                "--window" => settings.windowed = true,
                "--bench" => self.bench = true,
                "--bench-pattern" => {
                    self.bench = true;
                    self.pattern = true;
                }
                "--main" => self.virtual_display = false,
                "--virtual" => self.virtual_display = true,
                "--size" => {
                    let raw = args.next().context("Missing size")?;
                    let (w, h) = raw.split_once('x').context("Expected WxH")?;
                    let size = Size(w.parse()?, h.parse()?);
                    ensure!(size.valid(), "Invalid display size");
                    self.size = Some(size);
                }
                "--mbps" => {
                    settings.mbps = args.next().context("Missing bitrate")?.parse()?;
                    ensure!((1..=100).contains(&settings.mbps), "Expected 1–100 Mbps");
                }
                _ => bail!(
                    "frostlight [--machine HOST] [list | pick | app NAME | window ID | desktop] [--no-resize] [--view-only] [--no-clipboard] [--main | --virtual] [--window] [--mute] [--keyboard] [--cursor-percent N] [--bench | --bench-pattern] [--size WxH] [--mbps N]"
                ),
            }
        }
        Ok((self, extra))
    }
    pub(super) fn transfers(&self, allowed: bool) -> bool {
        allowed && self.machine.settings.clipboard && !self.bench
    }

    pub(super) fn follows(&self) -> bool {
        (self.virtual_display || self.target.window().is_some())
            && !self.floating
            && !self.machine.settings.view_only
            && self.machine.settings.resize
            && self.size.is_none()
            && !self.bench
    }

    pub(super) fn request(&self, primary: impl FnOnce() -> Result<Size>) -> Result<String> {
        let settings = &self.machine.settings;
        let rate = settings.mbps;
        match &self.target {
            Target::Pinned(bundle) => return Ok(format!("mirror {bundle} {rate}")),
            Target::Window(w) => return Ok(format!("window {} {} {rate}", w.id, w.pid)),
            Target::Desktop => {}
        }
        let Size(w, h) = match self.size {
            Some(size) => size,
            None => primary()?
                .fit()
                .context("Unsupported display aspect ratio")?,
        };
        let mode = if self.pattern {
            "pattern"
        } else if self.bench {
            "bench"
        } else if self.virtual_display {
            "virtual"
        } else {
            "main"
        };
        let audio = if self.bench {
            ""
        } else if settings.muted {
            " muted"
        } else {
            " audio"
        };
        Ok(format!("{mode} {w} {h} {rate} cursor2{audio}"))
    }
}

pub(super) fn parse(args: impl Iterator<Item = String>) -> Result<Option<Options>> {
    let (selector, args) = machine_args(args)?;
    let saved = Machines::load()?;
    parse_resolved(&saved, selector, args)
}

fn parse_resolved(
    saved: &Machines,
    selector: Option<String>,
    args: Vec<String>,
) -> Result<Option<Options>> {
    let machine = saved.resolve(selector.as_deref())?.clone();
    let mut args = args.into_iter().peekable();
    let mut opts = Options {
        machine,
        ..Default::default()
    };
    let request = match args.next_if(|arg| !arg.starts_with('-')).as_deref() {
        None | Some("desktop") => return opts.flags(args).map(|(o, _)| Some(o)),
        Some("remote") => {
            let bundle = args.next().context("Missing app identifier")?;
            ensure!(
                valid(&bundle) && args.next().is_none(),
                "Expected one app identifier"
            );
            opts.target = Target::Pinned(bundle);
            opts.machine.settings.windowed = true;
            return Ok(Some(opts));
        }
        Some("list") => Request::List,
        Some("pick") if args.next_if(|a| a == "--choose").is_some() => {
            let bundle = args
                .next()
                .filter(|b| valid(b))
                .context("Expected a bundle identifier after --choose")?;
            Request::Choose(bundle)
        }
        Some("pick") => Request::Pick,
        Some("app") => Request::App(args.next().context("Expected an application name")?),
        Some("window") => Request::Window(args.next().context("Expected a window ID")?.parse()?),
        Some(other) => bail!("Unknown command: {other}"),
    };
    let (mut opts, extra) = opts.flags(args)?;
    ensure!(
        !opts.virtual_display && !opts.bench && opts.size.is_none(),
        "Window mode uses the selected Mac window’s size"
    );
    if let Request::Window(id) = request
        && opts.companion
    {
        let pid = extra.owner.context("Companion window requires --owner PID")?;
        ensure!(id > 0 && pid > 0, "Invalid companion window");
        let app = extra.app.unwrap_or_else(|| "Mac".into());
        let title = extra.title.unwrap_or_else(|| app.clone());
        opts.target = Target::Window(Window {
            id,
            pid,
            app,
            title,
            bundle: String::new(),
            icon: vec![],
        });
        opts.machine.settings.windowed = true;
        return Ok(Some(opts));
    }
    let windows = apps::windows(&opts.machine)?;
    let Some(window) = select_window(request, extra.owner, windows, |choices| {
        picker::choose(&opts.machine.host, choices).context("Could not open the SDL window picker")
    })?
    else {
        return Ok(None);
    };
    opts.target = Target::Window(window);
    opts.machine.settings.windowed = true;
    Ok(Some(opts))
}

enum Request {
    List,
    Pick,
    Choose(String),
    App(String),
    Window(u32),
}

fn select_window(
    request: Request,
    owner: Option<i32>,
    mut windows: Vec<Window>,
    choose: impl FnOnce(&[Window]) -> Result<Option<usize>>,
) -> Result<Option<Window>> {
    match &request {
        Request::List => {
            for w in windows {
                println!("{}\t{}\t{}", w.id, w.app, w.title);
            }
            return Ok(None);
        }
        Request::App(name) => {
            let query = name.to_lowercase();
            windows.retain(|w| w.app.to_lowercase() == query);
            ensure!(
                !windows.is_empty(),
                "No open windows for {name}. Try frostlight list."
            );
        }
        Request::Window(id) => {
            windows.retain(|w| w.id == *id && owner.is_none_or(|pid| pid == w.pid));
            ensure!(
                windows.len() == 1,
                "Window no longer available. Try frostlight list."
            );
        }
        Request::Choose(bundle) => {
            windows.retain(|w| w.bundle == *bundle);
            ensure!(
                !windows.is_empty(),
                "No windows left for this app. Open a window and try again."
            );
        }
        Request::Pick => {}
    }
    ensure!(
        !windows.is_empty(),
        "No shareable windows on the Mac. Open a window in desktop mode first."
    );
    let index = if matches!(request, Request::Pick | Request::Choose(_)) || windows.len() > 1 {
        let Some(i) = choose(&windows)? else {
            return Ok(None);
        };
        i
    } else {
        0
    };
    Ok(Some(windows.swap_remove(index)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn choose_requires_an_explicit_selection_even_for_one_match() -> Result<()> {
        let windows = || {
            ["org.Other", "org.Mail", ""]
                .map(|bundle| Window {
                    id: 42,
                    pid: 55,
                    app: "Mail".into(),
                    title: "Inbox".into(),
                    bundle: bundle.into(),
                    icon: vec![],
                })
                .into()
        };
        let choose = || Request::Choose("org.Mail".into());
        assert!(
            select_window(choose(), None, windows(), |choices| {
                assert_eq!(choices.len(), 1);
                assert_eq!(choices[0].bundle, "org.Mail");
                Ok(None)
            })?
            .is_none()
        );
        let selected = select_window(choose(), None, windows(), |_| Ok(Some(0)))?.unwrap();
        assert_eq!((selected.id, selected.pid), (42, 55));
        assert!(
            select_window(
                Request::Choose("org.Gone".into()),
                None,
                windows(),
                |_| panic!()
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn pinned_launch() -> Result<()> {
        let parse = |s: &str| parse(s.split_whitespace().map(String::from));
        for bad in [
            "remote",
            "remote ../unsafe",
            "remote test extra",
            "remote -o",
        ] {
            assert!(parse(bad).is_err());
        }
        let flags = Settings {
            view_only: true,
            muted: true,
            keyboard: true,
            resize: false,
            clipboard: false,
            mbps: 12,
            ..Settings::default()
        };
        let mut o = Options::default();
        o.machine.settings = flags;
        let (o, _) = o.flags(["--mbps".to_string(), "32".to_string()].into_iter())?;
        let settings = &o.machine.settings;
        assert!(
            settings.view_only
                && settings.muted
                && !settings.resize
                && !settings.clipboard
                && settings.keyboard
        );
        assert_eq!(settings.mbps, 32);
        assert!(
            apps::resolve(
                &Machine::default(),
                "org.example.Mail",
                &mut &b"CHOOSE\n"[..]
            )?
            .is_none()
        );
        for bad in [
            "ERROR closed\n",
            "TARGET\t12\t34\tMail\tInbox",
            "TARGET\tbad\n",
        ] {
            assert!(
                apps::resolve(
                    &Machine::default(),
                    "org.example.Mail",
                    &mut bad.as_bytes()
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn pinned_reconnect() -> Result<()> {
        let bundle = "org.example.Mail";
        let mut o = Options {
            target: Target::Pinned(bundle.into()),
            ..Default::default()
        };
        let primary = || panic!("window requests must not query the desktop");
        assert_eq!(o.request(primary)?, "mirror org.example.Mail 20");
        let mut wire = &b"TARGET\t12\t34\tMail\tInbox\nFROST2 800 600 1 400 300 0\n"[..];
        let w = apps::resolve(&Machine::default(), bundle, &mut wire)?.unwrap();
        assert_eq!(wire, b"FROST2 800 600 1 400 300 0\n");
        assert_eq!(w.label(), "Mail — Inbox");
        o.target = Target::Window(w);
        assert_eq!(o.request(primary)?, "window 12 34 20");
        assert!(o.follows());
        o.machine.settings.view_only = true;
        assert!(!o.follows());
        Ok(())
    }

    #[test]
    fn display_modes() {
        let parse = |raw: &str| {
            Options::default()
                .flags(raw.split_whitespace().map(String::from))
                .map(|(o, _)| o)
        };
        let o = parse("").unwrap();
        assert!(
            !o.virtual_display
                && !o.machine.settings.muted
                && !o.machine.settings.windowed
                && !o.follows()
        );
        assert_eq!(o.machine.settings.mbps, 20);
        for (flags, mode) in [("", "main"), ("--virtual", "virtual"), ("--bench", "bench")] {
            let request = parse(flags)
                .unwrap()
                .request(|| Ok(Size(1280, 800)))
                .unwrap();
            assert_eq!(request.split_whitespace().next(), Some(mode));
        }
        assert!(parse("--virtual --window").unwrap().follows());
        assert!(!parse("--virtual --view-only").unwrap().follows());
        assert!(!parse("--virtual --size 1280x720").unwrap().follows());
        for bad in [
            "--size 1921x1080",
            "--size 0x600",
            "--size 720x480x2",
            "--mbps 101",
            "--mbps",
            "--unknown",
        ] {
            assert!(parse(bad).is_err());
        }
    }

    #[test]
    fn direct_pinned_and_companion_parsing() -> Result<()> {
        let saved = Machines {
            default: "0123456789abcdef".into(),
            machines: vec![Machine {
                id: "0123456789abcdef".into(),
                host: "studio".into(),
                settings: Settings::default(),
            }],
        };
        let run = |raw: &str| -> Result<Options> {
            let (selector, args) = machine_args(raw.split_whitespace().map(String::from))?;
            Ok(parse_resolved(&saved, selector, args)?.unwrap())
        };
        let primary = || Ok(Size(1920, 1080));

        let direct = run("desktop --virtual")?;
        assert_eq!(
            direct.request(primary)?,
            "virtual 1920 1080 20 cursor2 audio"
        );

        let pinned = run("remote org.example.Mail --machine id:0123456789abcdef")?;
        assert_eq!(pinned.request(|| panic!("unused"))?, "mirror org.example.Mail 20");
        assert_eq!(
            pinned.launcher_args("org.example.Mail"),
            ["launcher", "--choose", "org.example.Mail", "--machine", "id:0123456789abcdef"]
        );

        for bad in [
            "remote org.example.Mail --bench",
            "remote org.example.Mail --window",
            "pick --choose",
            "pick --choose ../bad",
        ] {
            assert!(run(bad).is_err());
        }

        let child = ChildWindow {
            id: 2580,
            pid: 1315,
            floating: true,
            app: "Messages".into(),
            title: "Photo".into(),
        };
        let cmd = direct.companion_command(&child)?;
        let argv: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let (selector, rest) = machine_args(argv.into_iter())?;
        let parsed = parse_resolved(&saved, selector, rest)?.unwrap();
        assert!(parsed.companion && parsed.floating && !parsed.follows());
        assert_eq!(
            parsed.request(|| panic!("unused"))?,
            "window 2580 1315 20"
        );
        Ok(())
    }

    #[test]
    fn unlock_hook_respects_mode_restrictions() {
        let mut o = Options::default();
        assert!(o.unlock_command().is_none());
        o.machine.settings.unlock_command = Some(vec![]);
        assert!(o.unlock_command().is_none());
        o.machine.settings.unlock_command = Some(vec!["".into()]);
        assert!(o.unlock_command().is_none());
        o.machine.settings.unlock_command = Some(vec!["/usr/local/bin/unlock-mac".into(), "--wait".into()]);
        let cmd = o.unlock_command().unwrap();
        assert_eq!(cmd.get_program(), "/usr/local/bin/unlock-mac");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new("--wait")]
        );
        o.machine.settings.view_only = true;
        assert!(o.unlock_command().is_none());
        o.machine.settings.view_only = false;
        o.bench = true;
        assert!(o.unlock_command().is_none());
    }
}
