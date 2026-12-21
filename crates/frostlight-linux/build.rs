fn main() {
    println!("cargo:rerun-if-changed=native/codec.c");
    let mut cc = cc::Build::new();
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
