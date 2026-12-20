#[cfg(target_os = "linux")]
mod clock;
#[cfg(target_os = "linux")]
mod connection;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "linux")]
mod manager;
mod protocol;
mod quic;
#[cfg(target_os = "linux")]
mod settings;
#[cfg(target_os = "linux")]
mod viewer;

#[cfg(target_os = "linux")]
pub(crate) fn hyprland_window_rule(name: &str, class: &str, size: Option<&str>) {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return;
    }
    let size = size.map_or(String::new(), |s| format!(",size=\"{s}\""));
    let rule = format!(
        "hl.window_rule({{name=\"{name}\",enabled=true,match={{class=\"{class}\"}},float=true,center=true{size}}})"
    );
    let Ok(mut child) = std::process::Command::new("hyprctl")
        .args(["eval", &rule])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while std::time::Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "linux")]
fn sibling(name: &str) -> std::path::PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join(name);
        if candidate.exists() {
            return candidate;
        }
    }
    settings::home().join(".local/lib/frostlight").join(name)
}

#[cfg(target_os = "linux")]
fn exec_sibling(name: &str, args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::os::unix::process::CommandExt;
    let path = sibling(name);
    let err = std::process::Command::new(&path).args(args).exec();
    Err(err).with_context(|| format!("Could not start {}", path.display()))
}

#[cfg(target_os = "linux")]
fn run_launcher(args: &[std::ffi::OsString]) -> anyhow::Result<()> {
    let first = args.first().and_then(|a| a.to_str());
    let cli_only = matches!(
        first,
        Some("--help" | "-h" | "--add-machine" | "--pin-desktop")
    );
    if !cli_only && std::env::var_os("FROSTLIGHT_LAUNCHER").as_deref() != Some("sdl".as_ref()) {
        hyprland_window_rule("frostlight-palette", "^frostlight-launcher$", Some("768 488"));
    }
    exec_sibling("frostlight-launcher", args)
}

#[cfg(target_os = "linux")]
fn report_viewer_error(err: &anyhow::Error) {
    let message = format!("Error: {err:#}\n");
    eprint!("{message}");
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| settings::home().join(".cache"));
    let _ = settings::atomic_write(dir.join("frostlight.log"), message.as_bytes());
    let summary = format!("{err:#}");
    let body = summary
        .lines()
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Run the same command in a terminal for details.");
    let _ = std::process::Command::new("notify-send")
        .args(["Frostlight could not connect", body])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    return host::run();
    #[cfg(target_os = "linux")]
    {
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        match args.first().and_then(|a| a.to_str()) {
            Some("doctor") => return exec_sibling("doctor", &args[1..]),
            Some("manager") => return manager::run(),
            Some("launcher") => return run_launcher(&args[1..]),
            Some("pick") if args.len() == 1 => return run_launcher(&["--windows".into()]),
            Some("--machine") if args.get(2).and_then(|a| a.to_str()) == Some("launcher") => {
                let mut forwarded = vec!["--machine".into(), args[1].clone()];
                forwarded.extend_from_slice(&args[3..]);
                return run_launcher(&forwarded);
            }
            _ => {}
        }
        if let Err(err) = viewer::run() {
            report_viewer_error(&err);
            std::process::exit(1);
        }
        Ok(())
    }
}
