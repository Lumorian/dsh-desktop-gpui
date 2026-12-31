//! Frame-paced movement for discrete wheels only. Touchpads and touch pans
//! already provide their own motion curve.
use gpui::{ScrollDelta, ScrollEvent, ScrollSource};
use std::time::Instant;

#[derive(Default)]
pub struct Wheel {
    remaining: f32,
    last_frame: Option<Instant>,
}

impl Wheel {
    pub fn accept(&mut self, event: &ScrollEvent, reduce_motion: bool) -> bool {
        if let ScrollDelta::Lines(lines) = event.delta
            && lines.y != 0.
            && matches!(event.source, ScrollSource::Pointer)
            && !reduce_motion
        {
            // Match GPUI List's 20 logical pixels per line, including when
            // several notches arrive before the next frame.
            self.remaining -= lines.y * 20.;
            true
        } else {
            self.clear();
            false
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn active(&self) -> bool {
        self.remaining != 0.
    }

    pub fn step(&mut self, now: Instant) -> f32 {
        let dt = self
            .last_frame
            .map_or(1. / 60., |t| now.duration_since(t).as_secs_f32());
        // Spend about 60% in the first frame. Preserve the full distance,
        // including the fractional remainder on the last frame.
        let rest = self.remaining * (-dt / 0.018).exp();
        let step = if rest.abs() < 0.5 {
            self.remaining
        } else {
            self.remaining - rest
        };
        // Stay inside the measured overscan, even on a burst of notches.
        let step = step.clamp(-200., 200.);
        self.remaining -= step;
        self.last_frame = self.active().then_some(now);
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};
    use std::time::Duration;

    fn notch(lines: f32) -> ScrollEvent {
        ScrollEvent {
            delta: ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        }
    }

    #[test]
    fn wheel_conserves_distance_at_different_refresh_rates() {
        for hz in [60., 120., 144.] {
            let mut wheel = Wheel::default();
            let mut now = Instant::now();
            let mut distance = 0.;
            for n in 0..40 {
                if n < 3 {
                    assert!(wheel.accept(&notch(3.), false));
                }
                let step = wheel.step(now);
                if n == 0 {
                    assert!((-60. ..-30.).contains(&step));
                }
                distance += step;
                now += Duration::from_secs_f32(1. / hz);
            }
            assert!(!wheel.active());
            assert!((distance + 180.).abs() < 0.001);
        }
    }

    #[test]
    fn reversing_and_switching_inputs_does_not_leave_a_tail() {
        let mut wheel = Wheel::default();
        let now = Instant::now();
        wheel.accept(&notch(3.), false);
        assert!(wheel.step(now) < 0.);
        wheel.accept(&notch(-3.), false);
        assert!(wheel.step(now + Duration::from_millis(16)) > 0.);
        let mut precise = notch(3.);
        precise.delta = ScrollDelta::Pixels(point(px(0.), px(1.)));
        assert!(!wheel.accept(&precise, false));
        assert!(!wheel.active());
        assert!(!wheel.accept(&notch(3.), true));
        assert!(!wheel.accept(
            &ScrollEvent {
                source: ScrollSource::Touch,
                ..notch(3.)
            },
            false
        ));
        assert!(!wheel.active());
    }
}
