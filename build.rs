mod build_profile;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(frostlight_client)");
    println!("cargo:rustc-check-cfg=cfg(frostlight_host)");
    let mut cc = cc::Build::new();
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let mac_client = target_os == "macos" && std::env::var_os("CARGO_FEATURE_MAC_CLIENT").is_some();
    match target_os.as_str() {
        "macos" if !mac_client => {
            println!("cargo:rustc-cfg=frostlight_host");
            println!("cargo:rerun-if-changed=mac");
            println!("cargo:rerun-if-changed=apple-session/ConsoleSession.h");
            println!("cargo:rerun-if-changed=protocol.h");
            println!("cargo:rerun-if-env-changed=OPUS_PREFIX");
            let prefix = std::env::var("OPUS_PREFIX")
                .ok()
                .or_else(|| {
                    let result = std::process::Command::new("brew")
                        .args(["--prefix", "opus"])
                        .output()
                        .ok()?;
                    result
                        .status
                        .success()
                        .then(|| String::from_utf8_lossy(&result.stdout).trim().to_owned())
                })
                .expect("Install Opus with brew install opus or set OPUS_PREFIX");
            cc.include(format!("{prefix}/include")).flag("-fobjc-arc");
            for name in [
                "Host",
                "LoginFocus",
                "Setup",
                "Audio",
                "Input",
                "Video",
                "Cursor",
                "Windows",
                "Catalog",
                "Clipboard",
                "Privacy",
                "PrivacySession",
            ] {
                cc.file(format!("mac/{name}.m"));
            }
            cc.compile("frostlight_mac");
            // Apple's linker can prefer the neighboring dylib even for -l static=opus.
            println!("cargo:rerun-if-changed={prefix}/lib/libopus.a");
            println!("cargo:rustc-link-arg={prefix}/lib/libopus.a");
            for lib in [
                "SystemConfiguration",
                "IOKit",
                "QuartzCore",
                "Cocoa",
                "ScreenCaptureKit",
                "VideoToolbox",
                "CoreMedia",
                "CoreVideo",
            ] {
                println!("cargo:rustc-link-lib=framework={lib}");
            }
        }
        "linux" | "macos" => {
            println!("cargo:rustc-cfg=frostlight_client");
            build_profile::configure(".");
            println!("cargo:rerun-if-changed=native/codec.c");
            // Use each package's matching include and link paths. Distros
            // can install FFmpeg under a versioned or multiarch prefix.
            let mut sdl_includes = Vec::new();
            for package in ["libavcodec", "libavutil", "sdl3"] {
                let mut config = pkg_config::Config::new();
                // An explicit /usr/lib64 from one dependency can shadow
                // another's private prefix, silently mixing FFmpeg majors.
                config.print_system_libs(false).print_system_cflags(false);
                if package == "sdl3" {
                    config.atleast_version("3.2.0");
                }
                let lib = config.probe(package).unwrap_or_else(|e| panic!("{e}"));
                if package == "sdl3" {
                    sdl_includes = lib.include_paths.clone();
                }
                cc.includes(lib.include_paths);
            }
            cc.file("native/codec.c").compile("frostlight_codec");
            if target_os == "macos" {
                println!("cargo:rerun-if-changed=mac/Viewer.m");
                let mut viewer = cc::Build::new();
                viewer
                    .flag("-fobjc-arc")
                    .includes(sdl_includes)
                    .file("mac/Viewer.m")
                    .compile("frostlight_mac_viewer");
                for lib in ["Cocoa", "ApplicationServices", "CoreGraphics"] {
                    println!("cargo:rustc-link-lib=framework={lib}");
                }
            }
        }
        _ => panic!("frostlight supports macOS and Linux"),
    }
}
