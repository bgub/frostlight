// Per-session counters live in the user's runtime directory. No window names,
// content or input events are recorded. The launcher ignores stale samples.
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf, time::Instant};

pub struct Metrics {
    path: PathBuf,
    previous: Instant,
    frames: u64,
    bytes: u64,
}
impl Metrics {
    pub fn new(machine: &str) -> Option<Self> {
        let dir = crate::settings::runtime_dir()
            .ok()?
            .join("frostlight")
            .join(machine);
        // The manager shares this runtime directory. A direct viewer may
        // create it first, before the service has started.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .ok()?;
        Some(Self {
            path: dir.join(format!("{}.stats", std::process::id())),
            previous: Instant::now(),
            frames: 0,
            bytes: 0,
        })
    }
    pub fn sample(&mut self, frames: u64, bytes: u64, telemetry: impl FnOnce() -> String) {
        let elapsed = self.previous.elapsed().as_secs_f64();
        if elapsed < 1. {
            return;
        }
        let fps = (frames - self.frames) as f64 / elapsed;
        let rate = (bytes - self.bytes) as f64 * 8e-6 / elapsed;
        let tmp = self.path.with_extension("tmp");
        if fs::write(&tmp, format!("{fps:.1} {rate:.2}")).is_ok() {
            let _ = fs::rename(&tmp, &self.path);
        }
        // Preserve the two-number launcher format in .stats.
        if fs::write(
            &tmp,
            format!("presented={frames} video_bytes={bytes} {}", telemetry()),
        )
        .is_ok()
        {
            let _ = fs::rename(&tmp, self.path.with_extension("media"));
        }
        self.previous = Instant::now();
        self.frames = frames;
        self.bytes = bytes;
    }
}
impl Drop for Metrics {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.path.with_extension("media"));
    }
}
