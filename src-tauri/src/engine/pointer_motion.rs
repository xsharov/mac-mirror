use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    pub origin: Point,
    pub width: f64,
    pub height: f64,
}

pub(super) fn click_count(
    previous: Option<(u32, Instant, i64, Point)>,
    button: u32,
    point: Point,
    now: Instant,
) -> i64 {
    previous
        .filter(|(last_button, time, _, last_point)| {
            *last_button == button
                && now.saturating_duration_since(*time) < Duration::from_millis(500)
                && (point.x - last_point.x).hypot(point.y - last_point.y) <= 4.0
        })
        .map_or(1, |(_, _, count, _)| count.saturating_add(1))
}

#[derive(Default)]
pub(super) struct PointerMotion {
    position: Option<Point>,
}

impl PointerMotion {
    pub(super) fn reset(&mut self) {
        self.position = None;
    }

    pub(super) fn position(&self, sampled: Point) -> Point {
        self.position.unwrap_or(sampled)
    }

    pub(super) fn advance(
        &mut self,
        sampled: Point,
        dx: f64,
        dy: f64,
        linear: bool,
        displays: &[Bounds],
    ) -> Option<Point> {
        if !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        let base = if linear {
            self.position(sampled)
        } else {
            sampled
        };
        let target = Point {
            x: base.x + dx,
            y: base.y + dy,
        };
        if !target.x.is_finite() || !target.y.is_finite() {
            return None;
        }
        let point = displays
            .iter()
            .filter(|bounds| bounds.width >= 1.0 && bounds.height >= 1.0)
            .map(|bounds| Point {
                x: target
                    .x
                    .clamp(bounds.origin.x, bounds.origin.x + bounds.width - 1.0),
                y: target
                    .y
                    .clamp(bounds.origin.y, bounds.origin.y + bounds.height - 1.0),
            })
            .min_by(|a, b| {
                let distance = |p: &Point| (p.x - target.x).hypot(p.y - target.y);
                distance(a).total_cmp(&distance(b))
            })
            .unwrap_or(target);
        self.position = Some(point);
        Some(point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_clicks_allow_small_jitter_but_not_a_different_target() {
        let now = Instant::now();
        let previous = Some((1, now, 1, Point { x: 10.0, y: 20.0 }));
        assert_eq!(
            click_count(
                previous,
                1,
                Point { x: 11.0, y: 21.0 },
                now + Duration::from_millis(100)
            ),
            2
        );
        assert_eq!(
            click_count(
                previous,
                1,
                Point { x: 100.0, y: 20.0 },
                now + Duration::from_millis(100)
            ),
            1
        );
        assert_eq!(
            click_count(
                previous,
                1,
                Point { x: 10.0, y: 20.0 },
                now + Duration::from_secs(1)
            ),
            1
        );
    }

    fn screen() -> [Bounds; 1] {
        [Bounds {
            origin: Point {
                x: -2000.0,
                y: -1000.0,
            },
            width: 6000.0,
            height: 4000.0,
        }]
    }

    #[test]
    fn queued_motion_accumulates_even_when_system_position_has_not_updated() {
        let sampled = Point { x: 100.0, y: 100.0 };
        let mut burst = PointerMotion::default();
        let mut slow = PointerMotion::default();
        let mut observed = sampled;
        for _ in 0..1000 {
            burst.advance(sampled, 0.25, -0.125, true, &screen());
            observed = slow
                .advance(observed, 0.25, -0.125, true, &screen())
                .unwrap();
        }
        assert_eq!(burst.position(sampled), observed);
        assert_eq!(observed, Point { x: 350.0, y: -25.0 });
    }

    #[test]
    fn reenter_and_native_mode_resample_the_system_cursor() {
        let mut motion = PointerMotion::default();
        let sampled = Point { x: 50.0, y: 10.0 };
        motion.advance(sampled, 20.0, 0.0, true, &screen());
        assert_eq!(
            motion
                .advance(sampled, 1.0, 0.0, false, &screen())
                .unwrap()
                .x,
            51.0
        );
        motion.reset();
        assert_eq!(
            motion
                .advance(sampled, 2.0, 0.0, true, &screen())
                .unwrap()
                .x,
            52.0
        );
    }

    #[test]
    fn movement_crosses_displays_and_discards_nonfinite_deltas() {
        let mut motion = PointerMotion::default();
        let displays = [
            Bounds {
                origin: Point { x: -100.0, y: 0.0 },
                width: 100.0,
                height: 100.0,
            },
            Bounds {
                origin: Point { x: 0.0, y: 0.0 },
                width: 200.0,
                height: 100.0,
            },
        ];
        let sampled = Point { x: -10.0, y: 10.0 };
        assert_eq!(
            motion
                .advance(sampled, 20.0, 0.0, true, &displays)
                .unwrap()
                .x,
            10.0
        );
        assert_eq!(
            motion
                .advance(sampled, 1000.0, 0.0, true, &displays)
                .unwrap()
                .x,
            199.0
        );
        assert!(
            motion
                .advance(sampled, f64::NAN, 0.0, true, &displays)
                .is_none()
        );
        assert_eq!(motion.position(sampled).x, 199.0);
    }
}
