use std::time::{Duration, Instant};

use crate::model::Edge;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Point {
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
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
    return_edge: Option<Edge>,
    returning: bool,
}

impl PointerMotion {
    pub(super) fn enter(&mut self, edge: Edge) {
        *self = Self {
            return_edge: Some(edge),
            ..Self::default()
        };
    }

    pub(super) fn returning(&self) -> bool {
        self.returning
    }

    pub(super) fn refresh_displays(&mut self, current: &mut Vec<Bounds>, updated: Vec<Bounds>) {
        if !updated.is_empty() && *current != updated {
            self.reset();
            *current = updated;
        }
    }

    pub(super) fn reset(&mut self) {
        self.position = None;
    }

    pub(super) fn position(&self, sampled: Point) -> Point {
        self.position.unwrap_or(sampled)
    }

    pub(super) fn advance_path(
        &mut self,
        sampled: Point,
        steps: &[(f64, f64)],
        displays: &[Bounds],
    ) -> Option<Point> {
        let mut point = sampled;
        for &(dx, dy) in steps {
            point = self.advance(point, dx, dy, true, displays)?;
        }
        Some(point)
    }

    pub(super) fn advance(
        &mut self,
        sampled: Point,
        dx: f64,
        dy: f64,
        linear: bool,
        displays: &[Bounds],
    ) -> Option<Point> {
        if self.returning || !dx.is_finite() || !dy.is_finite() {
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
        if let Some(edge) = self.return_edge
            && crosses_edge(edge, target, dx, dy, displays)
        {
            self.returning = true;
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

pub(super) fn tap_deltas(point: Point, dx: f64, dy: f64, displays: &[Bounds]) -> (f64, f64) {
    let axis = |p: f64, d: f64, lo: f64, hi: f64| {
        if p + d >= hi {
            hi - 1.0 - p
        } else if p + d <= lo {
            lo + 1.0 - p
        } else {
            d
        }
    };
    let (xmin, xmax, ymin, ymax) = displays.iter().fold(
        (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ),
        |(x0, x1, y0, y1), d| {
            (
                x0.min(d.origin.x),
                x1.max(d.origin.x + d.width),
                y0.min(d.origin.y),
                y1.max(d.origin.y + d.height),
            )
        },
    );
    (axis(point.x, dx, xmin, xmax), axis(point.y, dy, ymin, ymax))
}

fn crosses_edge(edge: Edge, target: Point, dx: f64, dy: f64, displays: &[Bounds]) -> bool {
    !displays.is_empty()
        && displays.iter().all(|display| match edge {
            Edge::Left => dx < 0.0 && target.x < display.origin.x,
            Edge::Right => dx > 0.0 && target.x > display.origin.x + display.width - 1.0,
            Edge::Top => dy < 0.0 && target.y < display.origin.y,
            Edge::Bottom => dy > 0.0 && target.y > display.origin.y + display.height - 1.0,
        })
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
    fn rotation_shrinks_the_return_edge_and_discards_the_old_position() {
        let origin = Point { x: 0.0, y: 0.0 };
        let mut displays = vec![Bounds {
            origin,
            width: 2560.0,
            height: 1440.0,
        }];
        let mut motion = PointerMotion::default();
        motion.enter(Edge::Right);
        motion
            .advance(origin, 2400.0, 100.0, true, &displays)
            .unwrap();
        motion.refresh_displays(
            &mut displays,
            vec![Bounds {
                origin,
                width: 1440.0,
                height: 2560.0,
            }],
        );
        let actual = Point {
            x: 1400.0,
            y: 2000.0,
        };
        let point = motion.advance(actual, 39.0, 0.0, true, &displays).unwrap();
        assert_eq!(point.x, 1439.0);
        assert!(!motion.returning());
        assert!(motion.advance(actual, 1.0, 0.0, true, &displays).is_none());
        assert!(motion.returning());
        motion.enter(Edge::Right);
        assert!(!motion.returning());
        assert!(motion.advance(point, -1.0, 0.0, true, &displays).is_some());
    }

    #[test]
    fn only_outward_motion_at_the_requested_outer_edge_returns_control() {
        for linear in [false, true] {
            for (edge, x, y, dx, dy) in [
                (Edge::Right, 3999.0, 0.0, 1.0, 0.0),
                (Edge::Left, -2000.0, 0.0, -1.0, 0.0),
                (Edge::Top, 0.0, -1000.0, 0.0, -1.0),
                (Edge::Bottom, 0.0, 2999.0, 0.0, 1.0),
            ] {
                let mut motion = PointerMotion::default();
                let point = Point { x, y };
                motion.enter(edge.opposite());
                assert!(motion.advance(point, dx, dy, linear, &screen()).is_some());
                motion.enter(edge);
                assert!(motion.advance(point, 0.0, 0.0, linear, &screen()).is_some());
                assert!(motion.advance(point, dx, dy, linear, &screen()).is_none());
                assert!(motion.returning());
            }
        }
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
    fn native_tap_does_not_add_a_batch_twice_at_an_outer_edge() {
        let display = Bounds {
            origin: Point { x: 0., y: -50. },
            width: 1440.,
            height: 2560.,
        };
        for (x, y, dx, dy) in [
            (1421., -40., 21., -12.),
            (17., 2500., -23., 10.),
            (0., -50., -1., -2.),
            (0., 10., 0., 5.),
            (100., -50., 2., 0.),
        ] {
            let (rx, ry) = tap_deltas(Point { x, y }, dx, dy, &[display]);
            assert!(x + rx > 0. && x + rx < 1440.);
            assert!(y + ry > -50. && y + ry < 2510.);
        }
        assert_eq!(
            tap_deltas(Point { x: 720., y: 100. }, 21., -8., &[display]),
            (21., -8.)
        );
    }

    #[test]
    fn paced_motion_follows_the_path_around_offset_display_corners() {
        let displays = [
            Bounds {
                origin: Point { x: 0., y: 0. },
                width: 100.,
                height: 100.,
            },
            Bounds {
                origin: Point { x: 100., y: 50. },
                width: 100.,
                height: 100.,
            },
        ];
        let start = Point { x: 98., y: 5. };
        let steps = [(10., 0.), (1., 50.)];
        let mut motion = PointerMotion::default();
        motion.enter(Edge::Right);
        assert_eq!(
            motion.advance_path(start, &steps, &displays),
            Some(Point { x: 100., y: 55. })
        );
        assert!(!motion.returning());
        assert_eq!(
            motion.advance_path(start, &[(99., 0.), (1., 0.)], &displays),
            None
        );
        assert!(motion.returning());
    }

    #[test]
    fn movement_crosses_displays_and_discards_nonfinite_deltas() {
        let mut motion = PointerMotion::default();
        motion.enter(Edge::Right);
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
        assert!(!motion.returning());
        motion.enter(Edge::Left);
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
