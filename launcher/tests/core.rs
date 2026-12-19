#[cfg(not(apple_session))]
#[test]
fn password_is_rejected_before_graphical_startup() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_frostlight-launcher"))
        .env_clear()
        .arg("--password")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(
        result.stderr,
        b"Error: Apple sign-in is unavailable in this build\n"
    );
    assert!(result.stdout.is_empty());
}
#[test]
fn build_profile_without_session() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_frostlight-launcher"))
        .env_clear()
        .arg("--build-profile")
        .output()
        .unwrap();
    assert!(result.status.success());
    let expected = if cfg!(apple_session) {
        "full\n"
    } else {
        "core\n"
    };
    assert_eq!(result.stdout, expected.as_bytes());
    assert!(result.stderr.is_empty());
}

#[test]
fn terminal_setup_and_picker_handoffs() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

    // The real launcher replaces itself with its sibling viewer. Keep both
    // executables in a private directory on the Cargo target filesystem.
    let binary = Path::new(env!("CARGO_BIN_EXE_frostlight-launcher"));
    let temp = tempfile::tempdir_in(binary.parent().unwrap())?;
    let root = temp.path();
    let launcher = root.join("frostlight-launcher");
    let viewer = root.join("frostlight");
    fs::hard_link(binary, &launcher)?;
    fs::write(
        &viewer,
        "#!/bin/sh\necho \"$@\" >> \"$HOME/calls\"\nexit 19\n",
    )?;
    fs::set_permissions(viewer, fs::Permissions::from_mode(0o700))?;

    let run = |backend: &str, args: &str| {
        Command::new(&launcher)
            .env_clear()
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", "relative")
            .env("XDG_RUNTIME_DIR", root)
            .env("WAYLAND_DISPLAY", "missing-test-socket")
            .env("FROSTLIGHT_LAUNCHER", backend)
            .args(args.split_whitespace())
            .output()
            .unwrap()
    };
    let sdl = |args: &str| run("sdl", args);
    let first = sdl("");
    assert!(!first.status.success());
    assert!(String::from_utf8(first.stderr)?.contains("--add-machine"));
    let config = root.join(".config/frostlight");
    fs::create_dir_all(&config)?;
    fs::write(config.join("settings.json"), r#"{"privacy":true}"#)?;
    assert!(sdl("--add-machine studio").status.success());
    assert!(sdl("--add-machine book").status.success());
    let path = config.join("machines.json");
    let bytes = fs::read(&path)?;
    let saved: serde_json::Value = serde_json::from_slice(&bytes)?;
    let studio = saved["default"].as_str().unwrap();
    let book = saved["machines"][1]["id"].as_str().unwrap();
    assert_eq!(saved["machines"][0]["id"], studio);
    assert_ne!(studio, book);

    for bad in [
        "--add-machine studio",
        "--add-machine -option",
        "--add-machine new extra",
        "--machines",
        "--machine missing",
        "--machine book --machine studio",
        "--choose ../bad",
        "--unknown",
        "org.Mail extra",
    ] {
        assert!(!sdl(bad).status.success(), "{bad}");
    }
    assert_eq!(bytes, fs::read(path)?);
    assert!(!run("invalid", "").status.success());
    #[cfg(target_os = "linux")]
    {
        assert!(!run("gpui", "--windows").status.success());
        let calls = root.join("calls");
        assert!(!calls.exists());

        // A failed GPUI startup can dispatch once. A failed viewer is final.
        assert_eq!(run("auto", "--windows").status.code(), Some(19));
    }
    #[cfg(not(target_os = "linux"))]
    {
        assert_eq!(sdl("--windows").status.code(), Some(19));
    }
    let calls = root.join("calls");
    assert_eq!(
        sdl("--machine book --choose org.Mail --private")
            .status
            .code(),
        Some(19)
    );
    assert_eq!(
        sdl("org.Mail --private --no-private").status.code(),
        Some(19)
    );
    assert_eq!(
        fs::read_to_string(calls)?,
        format!(
            "pick --private --machine id:{studio}\npick --choose org.Mail --private --machine id:{book}\nremote org.Mail --no-private --machine id:{studio}\n"
        )
    );
    Ok(())
}
