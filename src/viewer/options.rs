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
    pub(super) fn app_id(&self, m: &Machine, legacy: bool) -> String {
        match self {
            Self::Desktop => format!("frostlight-desktop-{}", m.id),
            Self::Pinned(bundle) => {
                if legacy {
                    format!("beam-remote-{bundle}")
                } else {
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
            }
            Self::Window(window) => window
                .identity(m, legacy)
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
pub(super) struct Options {
    pub(super) machine: Machine,
    pub(super) legacy: bool,
    pub(super) target: Target,
    owner: Option<i32>,
    pub(super) companion: bool,
    pub(super) floating: bool,
    companion_app: Option<String>,
    companion_title: Option<String>,
    virtual_display: bool,
    pub(super) bench: bool,
    pattern: bool,
    size: Option<Size>,
    privacy_override: Option<bool>,
    quic_override: Option<bool>,
    pub(super) check_console: bool,
}
impl Options {
    pub(super) fn sign_in(&self) -> Option<std::process::Command> {
        // A reconnect can offer sign-in only for the same opt-in app sessions.
        if !self.machine.allows_apple_session()
            || self.bench
            || !crate::settings::config()
                .with_file_name("apple-session-mac-mini")
                .is_file()
        {
            return None;
        }
        let helper = std::env::current_exe()
            .ok()?
            .with_file_name("frostlight-session");
        let mut cmd = std::process::Command::new(helper);
        cmd.arg("ensure");
        Some(cmd)
    }
    fn ensure_apple_session(&mut self) -> Result<()> {
        let Some(mut cmd) = self.sign_in() else {
            return Ok(());
        };
        let mirror = matches!(self.target, Target::Pinned(_));
        if let Some(result) = self.machine.managed_ensure(mirror) {
            self.check_console = result?;
            return Ok(());
        }
        if mirror {
            cmd.arg("--mirror");
        }
        let result = cmd
            .stderr(std::process::Stdio::inherit())
            .output()
            .context("Start the Frostlight Apple session helper")?;
        ensure!(result.status.success(), "Apple session did not start");
        self.check_console = result.stdout == b"CHECK_CONSOLE\n";
        Ok(())
    }
    pub(super) fn privacy(&self) -> bool {
        self.machine.settings.privacy
    }
    pub(super) fn quic(&self) -> bool {
        self.quic_override.unwrap_or_else(|| {
            self.machine.settings.quic || std::env::var("FROSTLIGHT_QUIC").as_deref() == Ok("1")
        })
    }
    pub(super) fn launcher_args(&self, bundle: &str) -> Vec<String> {
        LaunchIntent {
            target: LaunchTarget::Choose(bundle),
            private: self.privacy_override,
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
        if let Some(private) = self.privacy_override {
            cmd.arg(if private { "--private" } else { "--no-private" });
        }
        if let Some(quic) = self.quic_override {
            cmd.arg(if quic { "--quic" } else { "--no-quic" });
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
    fn flags(mut self, mut args: impl Iterator<Item = String>) -> Result<Self> {
        let settings = &mut self.machine.settings;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--private" | "--no-private" => {
                    settings.privacy = arg == "--private";
                    self.privacy_override = Some(settings.privacy);
                }
                "--quic" | "--no-quic" => {
                    settings.quic = arg == "--quic";
                    self.quic_override = Some(settings.quic);
                }
                _ if matches!(self.target, Target::Pinned(_)) => {
                    bail!("Expected one app identifier")
                }
                "--no-resize" => settings.resize = false,
                "--no-clipboard" => settings.clipboard = false,
                "--view-only" => settings.view_only = true,
                "--owner" => self.owner = Some(args.next().context("Missing PID")?.parse()?),
                "--companion" => self.companion = true,
                "--floating" => self.floating = true,
                "--app" => self.companion_app = Some(args.next().context("Missing app name")?),
                "--title" => self.companion_title = Some(args.next().context("Missing title")?),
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
                    "frostlight [--machine HOST] [list | pick | app NAME | window ID | desktop] [--no-resize] [--view-only] [--no-clipboard] [--private | --no-private] [--quic | --no-quic] [--main | --virtual] [--window] [--mute] [--keyboard] [--cursor-percent N] [--bench | --bench-pattern] [--size WxH] [--mbps N]"
                ),
            }
        }
        ensure!(
            !(self.bench && self.machine.settings.privacy),
            "Privacy mode is not supported in benchmark mode"
        );
        Ok(self)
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

    fn launch_target(&self) -> LaunchTarget<'_> {
        match &self.target {
            Target::Pinned(bundle) => LaunchTarget::Mirror(bundle),
            Target::Window(w) => LaunchTarget::Window {
                id: w.id,
                pid: w.pid,
            },
            Target::Desktop => LaunchTarget::Desktop {
                virtual_display: self.virtual_display,
            },
        }
    }

    pub(super) fn request(&self, primary: impl FnOnce() -> Result<Size>) -> Result<String> {
        let settings = &self.machine.settings;
        let rate = settings.mbps;
        let privacy = if settings.privacy { " private" } else { "" };
        let virtual_display = match self.launch_target() {
            LaunchTarget::Mirror(bundle) => return Ok(format!("mirror {bundle} {rate}{privacy}")),
            LaunchTarget::Window { id, pid } => {
                return Ok(format!("window {id} {pid} {rate}{privacy}"));
            }
            LaunchTarget::Desktop { virtual_display } => virtual_display,
            LaunchTarget::Choose(_) => bail!("A picker cannot start a stream"),
        };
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
        } else if virtual_display {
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
        Ok(format!("{mode} {w} {h} {rate} cursor2{audio}{privacy}"))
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
        legacy: machine.id == saved.default,
        machine,
        ..Default::default()
    };
    let request = match args.next_if(|arg| !arg.starts_with('-')).as_deref() {
        None | Some("desktop") => return opts.flags(args).map(Some),
        Some("remote") => {
            let bundle = args.next().context("Missing app identifier")?;
            ensure!(valid(&bundle), "Expected one app identifier");
            opts.legacy &= selector.is_none()
                && crate::settings::data()
                    .join(format!("applications/beam-remote-{bundle}.desktop"))
                    .is_file();
            opts.target = Target::Pinned(bundle);
            let mut opts = opts.flags(args)?;
            opts.ensure_apple_session()?;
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
    let mut opts = opts.flags(args)?;
    ensure!(
        !opts.virtual_display && !opts.bench && opts.size.is_none(),
        "Window mode uses the selected Mac window’s size"
    );
    if let Request::Window(id) = request
        && opts.companion
    {
        let pid = opts.owner.context("Companion window requires --owner PID")?;
        ensure!(id > 0 && pid > 0, "Invalid companion window");
        let app = opts.companion_app.clone().unwrap_or_else(|| "Mac".into());
        let title = opts.companion_title.clone().unwrap_or_else(|| app.clone());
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
    if matches!(request, Request::App(_) | Request::Window(_)) {
        opts.ensure_apple_session()?;
    }
    let windows = apps::windows(&opts.machine)?;
    let Some(window) = select_window(request, opts.owner, windows, |choices| {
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
        let o = o.flags(["--mbps".to_string(), "32".to_string()].into_iter())?;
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
                false,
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
                    false,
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
        let w = apps::resolve(&Machine::default(), false, bundle, &mut wire)?.unwrap();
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
        let parse = |raw: &str| Options::default().flags(raw.split_whitespace().map(String::from));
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
            "--bench --private",
            "--bench-pattern --private",
        ] {
            assert!(parse(bad).is_err());
        }
    }

    #[test]
    fn privacy_opt_in_requests() -> Result<()> {
        let parse = |raw: &str| Options::default().flags(raw.split_whitespace().map(String::from));
        let primary = || Ok(Size(1920, 1080));

        let normal = parse("")?;
        assert!(!normal.privacy());
        assert_eq!(normal.request(primary)?, "main 1920 1080 20 cursor2 audio");

        let private_main = parse("--private")?;
        assert!(private_main.privacy());
        assert_eq!(
            private_main.request(primary)?,
            "main 1920 1080 20 cursor2 audio private"
        );

        let private_virtual = parse("--virtual --mute --private")?;
        assert_eq!(
            private_virtual.request(primary)?,
            "virtual 1920 1080 20 cursor2 muted private"
        );

        let overridden = parse("--private --no-private --virtual")?;
        assert!(!overridden.privacy());
        assert_eq!(
            overridden.request(primary)?,
            "virtual 1920 1080 20 cursor2 audio"
        );

        let mut pinned = Options {
            target: Target::Pinned("org.example.Mail".into()),
            ..Default::default()
        };
        pinned.machine.settings.privacy = true;
        assert_eq!(
            pinned.request(|| panic!("unused"))?,
            "mirror org.example.Mail 20 private"
        );

        pinned.target = Target::Window(Window {
            id: 42,
            pid: 77,
            app: "Mail".into(),
            title: "Inbox".into(),
            bundle: "org.example.Mail".into(),
            icon: vec![],
        });
        assert_eq!(
            pinned.request(|| panic!("unused"))?,
            "window 42 77 20 private"
        );
        Ok(())
    }

    #[test]
    fn parse_privacy_propagation_for_direct_and_pinned() -> Result<()> {
        let machines = |privacy| Machines {
            default: "0123456789abcdef".into(),
            machines: vec![Machine {
                id: "0123456789abcdef".into(),
                host: "studio".into(),
                settings: Settings {
                    privacy,
                    ..Settings::default()
                },
            }],
        };
        let run = |saved: &Machines, raw: &str| -> Result<Options> {
            let (selector, args) = machine_args(raw.split_whitespace().map(String::from))?;
            Ok(parse_resolved(saved, selector, args)?.unwrap())
        };
        let primary = || Ok(Size(1920, 1080));

        let normal = machines(false);
        let direct = run(&normal, "desktop --virtual --private")?;
        assert!(direct.privacy());
        assert_eq!(
            direct.request(primary)?,
            "virtual 1920 1080 20 cursor2 audio private"
        );

        let private_default = machines(true);
        for (saved, flags, expected) in [
            (&normal, "", None),
            (
                &normal,
                "--machine id:0123456789abcdef --private",
                Some("--private"),
            ),
            (&private_default, "", Some("--private")),
            (&private_default, "--no-private", Some("--no-private")),
            (&normal, "--no-private --private", Some("--private")),
        ] {
            let pinned = run(saved, &format!("remote org.example.Mail {flags}"))?;
            let private = expected == Some("--private");
            assert_eq!(pinned.privacy(), private);
            let suffix = if private { " private" } else { "" };
            assert_eq!(
                pinned.request(|| panic!("unused"))?,
                format!("mirror org.example.Mail 20{suffix}")
            );
            let mut args = vec!["launcher", "--choose", "org.example.Mail"];
            args.extend(expected);
            args.extend(["--machine", "id:0123456789abcdef"]);
            assert_eq!(pinned.launcher_args("org.example.Mail"), args);
        }
        for bad in [
            "remote org.example.Mail --bench",
            "remote org.example.Mail --window",
            "pick --choose",
            "pick --choose ../bad",
        ] {
            assert!(run(&normal, bad).is_err());
        }

        assert!(run(&private_default, "--bench").is_err());
        let bench_override = run(&private_default, "--bench --no-private")?;
        assert!(!bench_override.privacy());
        assert_eq!(
            bench_override.request(primary)?,
            "bench 1920 1080 20 cursor2"
        );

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
        let parsed = parse_resolved(&normal, selector, rest)?.unwrap();
        assert!(parsed.companion && parsed.floating && !parsed.follows());
        assert!(parsed.privacy());
        assert_eq!(
            parsed.request(|| panic!("unused"))?,
            "window 2580 1315 20 private"
        );
        Ok(())
    }
}
