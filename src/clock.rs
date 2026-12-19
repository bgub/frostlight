use std::time::{Duration, Instant};

pub(crate) fn boottime() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // Both Linux CLOCK_BOOTTIME and macOS CLOCK_MONOTONIC_RAW include time
    // spent suspended, whereas Instant excludes suspend on both platforms.
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_BOOTTIME;
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_MONOTONIC_RAW;
    assert_eq!(unsafe { libc::clock_gettime(clock, &mut t) }, 0);
    Duration::new(t.tv_sec as _, t.tv_nsec as _)
}

// Compare two monotonic clocks. NTP steps and manual wall-clock changes
// must not tear down an active stream or terminate a private session.
#[derive(Clone, Copy)]
pub(crate) struct Tick {
    boot: Duration,
    awake: Instant,
}

impl Tick {
    pub fn now() -> Self {
        Self {
            boot: boottime(),
            awake: Instant::now(),
        }
    }

    pub fn resumed_since(self, before: Self) -> bool {
        self.boot
            .saturating_sub(before.boot)
            .saturating_sub(self.awake.duration_since(before.awake))
            > Duration::from_secs(2)
    }
}

#[test]
fn suspend_vs_slow_render() {
    let t = Tick::now();
    let after = |elapsed, awake| Tick {
        boot: t.boot + Duration::from_secs(elapsed),
        awake: t.awake + Duration::from_secs(awake),
    };
    assert!(after(30, 1).resumed_since(t));
    assert!(!after(30, 30).resumed_since(t));
    assert!(!after(30, 28).resumed_since(t));
}
