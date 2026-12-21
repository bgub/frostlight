use gpui::{ScrollDelta, px};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Scroll {
    pending: ScrollDelta,
    last_input: Option<Instant>,
    last_step: Option<Instant>,
}

impl Scroll {
    pub(super) fn step(&mut self, delta: ScrollDelta, now: Instant) -> isize {
        // One row is 52 px plus a 2 px gap. GPUI Wayland sends three lines per notch.
        let line = px(18.);
        if delta.pixel_delta(line).y == px(0.) {
            return 0;
        }
        if self
            .last_input
            .replace(now)
            .is_some_and(|last| now.duration_since(last) > Duration::from_millis(200))
        {
            self.pending = ScrollDelta::default();
        }
        // GPUI discards the remainder on direction or input-unit changes.
        self.pending = self.pending.coalesce(delta);
        let y = f32::from(self.pending.pixel_delta(line).y);
        if y.abs() < 54. {
            return 0;
        }
        // Never queue a fling for later playback. Keep physical wheel notches responsive.
        self.pending = ScrollDelta::default();
        if delta.precise()
            && self
                .last_step
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(65))
        {
            return 0;
        }
        self.last_step = Some(now);
        if y > 0. { -1 } else { 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    fn pixels(y: f32) -> ScrollDelta {
        ScrollDelta::Pixels(point(px(0.), px(y)))
    }
    fn lines(y: f32) -> ScrollDelta {
        ScrollDelta::Lines(point(0., y))
    }

    #[test]
    fn trackpad_accumulates_and_bounds_a_fling() {
        let mut scroll = Scroll::default();
        let now = Instant::now();
        for _ in 0..17 {
            assert_eq!(scroll.step(pixels(-3.), now), 0);
        }
        assert_eq!(scroll.step(pixels(-3.), now), 1);
        for ms in 1..65 {
            assert_eq!(
                scroll.step(pixels(-500.), now + Duration::from_millis(ms)),
                0
            )
        }
        assert_eq!(scroll.step(pixels(-1.), now + Duration::from_millis(75)), 0);
        assert_eq!(
            scroll.step(pixels(500.), now + Duration::from_millis(80)),
            -1
        );
    }

    #[test]
    fn wheel_notches_and_fractional_steps() {
        let mut scroll = Scroll::default();
        let now = Instant::now();
        for y in [0.75, 0.75, 0.75] {
            assert_eq!(scroll.step(lines(y), now), 0)
        }
        assert_eq!(scroll.step(lines(0.75), now), -1);
        assert_eq!(scroll.step(lines(-3.), now), 1);
        assert_eq!(scroll.step(lines(-30.), now), 1);
    }

    #[test]
    fn partial_gestures_do_not_leak() {
        let mut scroll = Scroll::default();
        let now = Instant::now();
        assert_eq!(scroll.step(pixels(50.), now), 0);
        assert_eq!(scroll.step(pixels(-50.), now), 0);
        assert_eq!(
            scroll.step(pixels(-4.), now + Duration::from_millis(300)),
            0
        );
        assert_eq!(
            scroll.step(lines(-2.9), now + Duration::from_millis(310)),
            0
        );
        assert_eq!(
            scroll.step(
                ScrollDelta::Pixels(point(px(100.), px(0.))),
                now + Duration::from_millis(320)
            ),
            0
        );
    }
}
