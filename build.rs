fn main() {
    let mut cc = cc::Build::new();
    match std::env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "macos" => {
            println!("cargo:rerun-if-changed=mac");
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
        "linux" => {
            println!("cargo:rerun-if-changed=native/codec.c");
            // Use each package's matching include and link paths. Distros
            // can install FFmpeg under a versioned or multiarch prefix.
            for package in ["libavcodec", "libavutil", "sdl3"] {
                let mut config = pkg_config::Config::new();
                // An explicit /usr/lib64 from one dependency can shadow
                // another's private prefix, silently mixing FFmpeg majors.
                config.print_system_libs(false).print_system_cflags(false);
                if package == "sdl3" {
                    config.atleast_version("3.2.0");
                }
                let lib = config.probe(package).unwrap_or_else(|e| panic!("{e}"));
                cc.includes(lib.include_paths);
            }
            cc.file("native/codec.c").compile("frostlight_codec");
        }
        _ => panic!("frostlight supports macOS and Linux"),
    }
}
