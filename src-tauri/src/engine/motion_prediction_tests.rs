use super::*;
use crate::engine::pointer_motion::PointerMotion;
use crate::model::Edge;

const SCREEN: [Bounds; 1] = [Bounds {
    origin: Point { x: 0.0, y: 0.0 },
    width: 1440.0,
    height: 900.0,
}];

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn at(x: f64, y: f64) -> Point {
    Point { x, y }
}

fn steady(end: Instant, point: Point, dx: f64, dy: f64) -> Prediction {
    let mut p = Prediction::default();
    for i in (0..=4).rev() {
        let now = end - ms(2 * i);
        let point = at(point.x - dx * i as f64, point.y - dy * i as f64);
        assert!(
            p.receive(point, 9 - i as u32 * 2, now, now, &SCREEN)
                .is_none()
        );
    }
    p
}

#[test]
fn spaced_checkpoints_keep_gliding_through_a_network_stall_and_stop_on_idle() {
    for interval in [12u64, 16, 20, 22] {
        let start = Instant::now();
        let mut p = Prediction::default();
        for i in 0..=2 {
            let t = i * interval;
            let arrival = start + ms(t);
            p.receive(
                at(200. + t as f64, 100.),
                t as u32 + 1,
                arrival,
                arrival,
                &SCREEN,
            );
            assert_eq!(p.deadline().is_some(), i == 2);
        }
        let end = start + ms(2 * interval);
        let target = p.confirmed;
        let mut shown = target;
        for offset in (16..=48).step_by(4) {
            let next = p.tick(end + ms(offset), &SCREEN).unwrap().point;
            assert!(next.x > shown.x && next.x <= target.x + LIMIT);
            shown = next;
        }
        p.idle(end + ms(109));
        assert_eq!(p.tick(end + ms(125), &SCREEN).unwrap().point, target);
        assert!(p.deadline().is_none());
    }
}

#[test]
fn sparse_reversals_and_long_idle_do_not_predict() {
    let start = Instant::now();
    let mut p = Prediction::default();
    for (time, x) in [(1, 100.), (17, 120.), (33, 100.), (56, 80.), (72, 60.)] {
        let now = start + ms(time as u64);
        p.receive(at(x, 100.), time, now, now, &SCREEN);
        assert!(p.deadline().is_none());
    }
}

#[test]
fn silence_starts_a_short_decelerating_glide_with_a_radial_limit() {
    let end = Instant::now();
    let base = at(600., 300.);
    let mut p = steady(end, base, 6., -8.);
    assert_eq!(p.deadline(), Some(end + ms(16)));
    assert!(p.tick(end + ms(15), &SCREEN).is_none());
    let mut last_speed = f64::INFINITY;
    for i in 0..9 {
        let step = p.tick(end + ms(16 + i * 4), &SCREEN).unwrap();
        let speed = step.dx.hypot(step.dy);
        assert!(step.dx > 0.0 && step.dy < 0.0 && speed < last_speed);
        assert!((step.dx * 4. + step.dy * 3.).abs() < 1e-8);
        assert!((step.point.x - base.x).hypot(step.point.y - base.y) <= LIMIT + 1e-8);
        last_speed = speed;
    }
    assert!(p.tick(end + ms(100), &SCREEN).is_none());
    assert!(p.tick(end + ms(141), &SCREEN).is_none());
    assert!(p.correcting());
    assert_eq!(p.tick(end + ms(157), &SCREEN).unwrap().point, base);
    assert!(p.deadline().is_none());
    assert!(p.finish().is_none());
}

#[test]
fn idle_marker_prevents_drift_and_late_marker_restores_the_original_position() {
    let end = Instant::now();
    let base = at(300., 200.);
    let mut p = steady(end, base, 2., 0.);
    p.idle(end + ms(9));
    assert_eq!(p.deadline(), None);
    assert!(p.tick(end + ms(50), &SCREEN).is_none());
    let mut p = steady(end, base, 2., 0.);
    let ahead = p.tick(end + ms(20), &SCREEN).unwrap().point;
    p.idle(end + ms(22));
    let halfway = p.tick(end + ms(30), &SCREEN).unwrap().point;
    assert!(base.x < halfway.x && halfway.x < ahead.x);
    assert_eq!(p.tick(end + ms(38), &SCREEN).unwrap().point, base);
    assert_eq!(p.deadline(), None);
}

#[test]
fn recovered_burst_tracks_updated_target_and_does_not_count_predicted_distance_twice() {
    let end = Instant::now();
    let base = at(300., 200.);
    let mut p = steady(end, base, 2., 0.);
    let mut delta = p.tick(end + ms(20), &SCREEN).unwrap().dx;
    let mut shown = base.x + delta;
    let mut actual = base;
    for (n, offset) in [12., 20., 24., 28., 32.].into_iter().enumerate() {
        actual = at(base.x + offset, base.y);
        let now = end + ms(25 + 4 * n as u64);
        let step = p
            .receive(actual, 9 + offset as u32, now, now, &SCREEN)
            .unwrap();
        assert!(step.point.x >= shown && step.point.x <= actual.x);
        shown = step.point.x;
        delta += step.dx;
    }
    assert_eq!(shown, actual.x);
    assert_eq!(base.x + delta, actual.x);
    assert!(!p.correcting());
    assert!(p.finish().is_none());
}

#[test]
fn delayed_steps_in_the_same_direction_do_not_pull_the_cursor_back() {
    let end = Instant::now();
    let base = at(300., 200.);
    let mut p = steady(end, base, 2., 0.);
    let mut shown = p.tick(end + ms(48), &SCREEN).unwrap().point;
    assert_eq!(shown, at(318., 200.));
    for i in 1..=16 {
        let now = end + ms(54 + i);
        let actual = at(base.x + 2. * i as f64, base.y);
        let step = p.receive(actual, 9 + i as u32 * 2, now, now, &SCREEN);
        let next = step.map_or(actual, |step| step.point);
        assert!(next.x >= shown.x);
        shown = next;
    }
    let _ = p.tick(end + ms(74), &SCREEN);
    assert_eq!(p.shown, at(332., 200.));
    assert!(p.finish().is_none());
}

#[test]
fn partial_catch_up_does_not_stick_when_the_last_message_is_lost() {
    let end = Instant::now();
    let base = at(300., 200.);
    let mut p = steady(end, base, 2., 0.);
    let lead = p.tick(end + ms(36), &SCREEN).unwrap();
    let receipt = end + ms(45);
    let final_point = at(302., 200.);
    let step = p
        .receive(final_point, 11, receipt, receipt, &SCREEN)
        .unwrap();
    assert!(step.point.x > lead.point.x);
    assert!(step.point.x - final_point.x < lead.point.x - base.x);
    while let Some(at) = p.deadline() {
        assert!(at <= receipt + EXPIRE + RECOVER);
        p.tick(at, &SCREEN);
    }
    assert_eq!(p.shown, final_point);
    assert_eq!(p.finish().map(|s| s.point), None);
}

#[test]
fn reversal_and_input_barrier_restore_the_confirmed_target_exactly_once() {
    let end = Instant::now();
    let base = at(500., 300.);
    let mut p = steady(end, base, 3., 1.);
    let lead = p.tick(end + ms(24), &SCREEN).unwrap();
    let next = at(495., 295.);
    let receipt = end + ms(27);
    let first = p.receive(next, 11, receipt, receipt, &SCREEN).unwrap();
    assert_eq!(first.point, lead.point);
    let middle = p.tick(receipt + ms(8), &SCREEN).unwrap();
    assert!(middle.dx < 0. && middle.dy < 0.);
    let click = p.finish().unwrap();
    assert_eq!(click.point, next);
    assert_eq!(middle.point.x + click.dx, next.x);
    assert!(p.finish().is_none());
    assert_eq!(p.deadline(), None);
    assert!(p.tick(receipt + ms(100), &SCREEN).is_none());
}

#[test]
fn unstable_slow_legacy_or_old_motion_cannot_arm_a_timer() {
    let end = Instant::now();
    let base = at(500., 300.);
    assert_eq!(steady(end, base, 0.1, 0.).deadline(), None);
    for (time, point) in [
        (0, at(503., 300.)),
        (33, at(505., 300.)),
        (11, at(500., 307.)),
        (11, at(499., 300.)),
        (9, at(499., 300.)),
        (11, at(500., 300.)),
    ] {
        let mut p = steady(end, base, 3., 0.);
        assert!(p.receive(point, time, end, end, &SCREEN).is_none());
        assert_eq!(p.deadline(), None);
    }
    let mut p = steady(end, base, 3., 0.);
    assert!(p.tick(end + ms(100), &SCREEN).is_none());
    assert_eq!(p.deadline(), None);
}

#[test]
fn only_actual_motion_can_cross_a_display_or_return_edge() {
    let end = Instant::now();
    let base = at(1434., 250.);
    let mut p = steady(end, base, 4., 0.);
    assert!(p.tick(end + ms(16), &SCREEN).is_none());
    let mut pointer = PointerMotion::default();
    pointer.enter(Edge::Right);
    let base = at(1428., 250.);
    let mut p = steady(end, base, 4., 0.);
    assert!(p.tick(end + ms(16), &SCREEN).unwrap().point.x > base.x);
    assert!(p.tick(end + ms(24), &SCREEN).is_none());
    let real = pointer.advance(base, 8., 0., true, &SCREEN).unwrap();
    assert_eq!(real.x, 1436.);
    assert!(!pointer.returning());
    assert!(pointer.advance(real, 4., 0., true, &SCREEN).is_none());
    assert!(pointer.returning());
    let mut p = steady(end, base, 4., 0.);
    p.tick(end + ms(16), &SCREEN).unwrap();
    let next = at(1450., 250.);
    let screens = [
        SCREEN[0],
        Bounds {
            origin: at(1440., 0.),
            ..SCREEN[0]
        },
    ];
    assert_eq!(
        p.receive(next, 15, end, end + ms(32), &screens)
            .unwrap()
            .point,
        next
    );
    assert_eq!(p.deadline(), None);
}
