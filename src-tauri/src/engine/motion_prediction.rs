use std::time::{Duration, Instant};

use super::{
    motion_timing::elapsed_ms,
    pointer_motion::{Bounds, Point},
};

const SILENCE: Duration = Duration::from_millis(16);
const FRAME: Duration = Duration::from_millis(4);
const GLIDE: Duration = Duration::from_millis(36);
const RECOVER: Duration = Duration::from_millis(16);
const EXPIRE: Duration = Duration::from_millis(125);
const LIMIT: f64 = 24.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct Step {
    pub point: Point,
    pub dx: f64,
    pub dy: f64,
}

#[derive(Default)]
struct Velocity {
    sample: Option<(u32, Point)>,
    x: f64,
    y: f64,
    span: Duration,
    count: u8,
    sparse: bool,
}

impl Velocity {
    fn update(&mut self, time: u32, point: Point) -> bool {
        let last = self.sample.replace((time, point));
        let Some((interval, base)) =
            last.and_then(|(previous, base)| Some((elapsed_ms(previous, time)?, base)))
        else {
            self.count = 0;
            return false;
        };
        let dt = Duration::from_millis(u64::from(interval));
        if dt.is_zero() {
            if (point.x - base.x) * self.x + (point.y - base.y) * self.y < 0.0 {
                self.count = 0;
                return false;
            }
            self.sample = last;
            return self.steady();
        }
        let ms = dt.as_secs_f64() * 1000.0;
        let x = (point.x - base.x) / ms;
        let y = (point.y - base.y) / ms;
        let speed = x.hypot(y);
        let old = self.x.hypot(self.y);
        if !speed.is_finite() || speed < 0.12 || interval > 22 {
            self.count = 0;
            return false;
        }
        let sparse = interval > 10;
        if self.count == 0
            || self.sparse != sparse
            || x * self.x + y * self.y < 0.85 * speed * old
            || speed < old * 0.4
            || speed > old * 2.5
        {
            self.x = x;
            self.y = y;
            self.span = dt;
            self.count = 1;
            self.sparse = sparse;
        } else {
            let weight = ms / (ms + 5.0);
            self.x += weight * (x - self.x);
            self.y += weight * (y - self.y);
            self.span += dt;
            self.count = self.count.saturating_add(1);
        }
        self.steady()
    }

    fn steady(&self) -> bool {
        if self.sparse {
            self.count >= 2
        } else {
            self.count >= 3 && self.span >= Duration::from_millis(6)
        }
    }

    fn project(&self, base: Point, elapsed: Duration) -> Point {
        let t = (elapsed.as_secs_f64() / GLIDE.as_secs_f64()).min(1.0);
        let span = (GLIDE.as_millis() as f64 / 2.0).min(LIMIT / self.x.hypot(self.y));
        let scale = span * t * (2.0 - t);
        Point {
            x: base.x + self.x * scale,
            y: base.y + self.y * scale,
        }
    }
}

#[derive(Default, Clone, Copy)]
enum Phase {
    #[default]
    Rest,
    Armed(Instant),
    Moving(Instant),
    CatchingUp(Instant),
    Correcting {
        from: Point,
        start: Instant,
    },
}

#[derive(Default)]
pub(super) struct Prediction {
    velocity: Velocity,
    confirmed: Point,
    shown: Point,
    phase: Phase,
    next: Option<Instant>,
}

impl Prediction {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next
    }

    pub(super) fn correcting(&self) -> bool {
        matches!(self.phase, Phase::Correcting { .. })
    }

    pub(super) fn receive(
        &mut self,
        point: Point,
        time: u32,
        arrival: Instant,
        now: Instant,
        displays: &[Bounds],
    ) -> Option<Step> {
        let previous = std::mem::replace(&mut self.confirmed, point);
        let steady = self.velocity.update(time, point);
        if matches!(self.phase, Phase::Moving(_) | Phase::CatchingUp(_)) {
            let began = match self.phase {
                Phase::CatchingUp(at) => at,
                _ => now,
            };
            let dx = point.x - previous.x;
            let dy = point.y - previous.y;
            let progress =
                |origin: Point| dx * (self.shown.x - origin.x) + dy * (self.shown.y - origin.y);
            let eased = Point {
                x: self.shown.x + dx * 0.25,
                y: self.shown.y + dy * 0.25,
            };
            if progress(point) > 0.0
                && same_display(self.shown, point, displays)
                && same_display(self.shown, eased, displays)
                && now.saturating_duration_since(began) < EXPIRE
            {
                self.phase = Phase::CatchingUp(began);
                self.next = Some(began + EXPIRE);
                return Some(self.move_to(eased));
            }
            self.reconcile(if progress(previous) < 0.0 { now } else { began });
        }
        if self.correcting() {
            if same_display(self.shown, point, displays) {
                return Some(self.correction(now));
            }
            self.rest();
            return Some(self.move_to(point));
        }
        self.shown = point;
        if steady && now.saturating_duration_since(arrival) < SILENCE + GLIDE {
            let first = (arrival + SILENCE).max(now + FRAME);
            self.phase = Phase::Armed(first);
            self.next = Some(first);
        } else {
            self.rest();
        }
        None
    }

    pub(super) fn idle(&mut self, now: Instant) {
        self.velocity = Velocity::default();
        if self.shown == self.confirmed {
            self.rest();
        } else if !self.correcting() {
            self.reconcile(now);
        }
    }

    pub(super) fn finish(&mut self) -> Option<Step> {
        let step = (self.shown != self.confirmed).then(|| self.move_to(self.confirmed));
        *self = Self::default();
        step
    }

    pub(super) fn tick(&mut self, now: Instant, displays: &[Bounds]) -> Option<Step> {
        if now < self.next? {
            return None;
        }
        let first = match self.phase {
            Phase::Armed(first) | Phase::Moving(first) => first,
            Phase::CatchingUp(_) => {
                self.idle(now);
                return None;
            }
            Phase::Correcting { .. } => return Some(self.correction(now)),
            Phase::Rest => return None,
        };
        let age = now.saturating_duration_since(first);
        if age >= EXPIRE {
            self.idle(now);
            return None;
        }
        let elapsed = age + FRAME;
        if matches!(self.phase, Phase::Armed(_)) && elapsed > GLIDE {
            self.rest();
            return None;
        }
        let target = self.velocity.project(self.confirmed, elapsed);
        if !same_display(self.confirmed, target, displays) {
            if self.shown == self.confirmed {
                self.rest();
            } else {
                self.next = Some(first + EXPIRE);
            }
            return None;
        }
        self.phase = Phase::Moving(first);
        self.next = Some(if elapsed < GLIDE {
            now + FRAME
        } else {
            first + EXPIRE
        });
        Some(self.move_to(target))
    }

    fn rest(&mut self) {
        self.phase = Phase::Rest;
        self.next = None;
    }

    fn reconcile(&mut self, now: Instant) {
        self.phase = Phase::Correcting {
            from: self.shown,
            start: now,
        };
        self.next = Some(now + FRAME);
    }

    fn correction(&mut self, now: Instant) -> Step {
        let Phase::Correcting { from, start } = self.phase else {
            unreachable!();
        };
        let age = now.saturating_duration_since(start);
        if age >= RECOVER {
            self.rest();
            return self.move_to(self.confirmed);
        }
        self.next = Some((now + FRAME).min(start + RECOVER));
        let t = age.as_secs_f64() / RECOVER.as_secs_f64();
        let t = t * t * (3.0 - 2.0 * t);
        self.move_to(Point {
            x: from.x + (self.confirmed.x - from.x) * t,
            y: from.y + (self.confirmed.y - from.y) * t,
        })
    }

    fn move_to(&mut self, point: Point) -> Step {
        let previous = std::mem::replace(&mut self.shown, point);
        Step {
            point,
            dx: point.x - previous.x,
            dy: point.y - previous.y,
        }
    }
}

fn same_display(a: Point, b: Point, displays: &[Bounds]) -> bool {
    displays.iter().any(|d| {
        [a, b].iter().all(|p| {
            p.x > d.origin.x + 1.0
                && p.x < d.origin.x + d.width - 2.0
                && p.y > d.origin.y + 1.0
                && p.y < d.origin.y + d.height - 2.0
        })
    })
}

#[cfg(test)]
#[path = "motion_prediction_tests.rs"]
mod tests;
