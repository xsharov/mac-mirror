use std::time::{Duration, Instant};

use super::super::motion_timing::source_interval;

const BASE_DELAY: Duration = Duration::from_millis(2);
const NORMAL_LIMIT: Duration = Duration::from_millis(6);
const RECOVERY_LIMIT: Duration = Duration::from_millis(10);
pub(super) const BURST_LIMIT: Duration = Duration::from_millis(17);
const STALL: Duration = Duration::from_millis(8);
const MAX_GAP: Duration = Duration::from_millis(125);
const BASELINE_WINDOW: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
struct Sample {
    time: u32,
    arrival: Instant,
    earliest: Instant,
    due: Instant,
}

#[derive(Default)]
pub(super) struct MotionClock {
    previous: Option<Sample>,
    delay: Duration,
    floor: Option<(Instant, Duration)>,
    last_stall: Option<Instant>,
}

impl MotionClock {
    pub(super) fn schedule(&mut self, time: u32, arrival: Instant) -> Instant {
        let Some((previous, step)) = self.previous.and_then(|sample| {
            let step = source_interval(sample.time, time)?;
            (arrival.saturating_duration_since(sample.arrival) <= MAX_GAP).then_some((sample, step))
        }) else {
            self.delay = BASE_DELAY;
            self.floor = None;
            self.last_stall = None;
            self.previous = Some(Sample {
                time,
                arrival,
                earliest: arrival,
                due: arrival,
            });
            return arrival;
        };
        let mut earliest = (previous.earliest + step).min(arrival);
        let mut late = arrival.saturating_duration_since(earliest);
        let (since, minimum) = self.floor.get_or_insert((arrival, late));
        *minimum = (*minimum).min(late);
        if arrival.saturating_duration_since(*since) >= BASELINE_WINDOW {
            earliest += *minimum;
            late -= *minimum;
            self.floor = None;
        }
        let gap = arrival.saturating_duration_since(previous.arrival);
        if gap.saturating_sub(step) > STALL
            && late > STALL
            && self
                .last_stall
                .replace(arrival)
                .is_some_and(|at| arrival.saturating_duration_since(at) < MAX_GAP)
        {
            self.delay = self.delay.max(late.min(BURST_LIMIT));
        }
        self.delay = if late > self.delay && self.delay < NORMAL_LIMIT {
            (self.delay + step.min(Duration::from_micros(500))).min(NORMAL_LIMIT)
        } else {
            self.delay.saturating_sub(step / 50).max(BASE_DELAY)
        };
        let target = earliest + self.delay;
        let debt = (previous.due + step).saturating_duration_since(target);
        let due = if debt >= Duration::from_millis(1) {
            let speed = (debt.as_micros().div_ceil(4_000) as u32).max(2);
            target.max(previous.due + step / speed)
        } else {
            target.max(previous.due)
        };
        let due = due.clamp(arrival, arrival + RECOVERY_LIMIT.max(self.delay));
        self.previous = Some(Sample {
            time,
            arrival,
            earliest,
            due,
        });
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn immediate_start_idle_legacy_and_steady_stream() {
        let start = Instant::now();
        let mut clock = MotionClock::default();
        assert_eq!(clock.schedule(1, start), start);
        for n in 1..1000 {
            let arrival = start + ms(n);
            assert_eq!(clock.schedule(n as u32 + 1, arrival), arrival + BASE_DELAY);
        }
        assert_eq!(clock.schedule(1051, start + ms(1050)), start + ms(1050));
        assert_eq!(clock.schedule(0, start + ms(1051)), start + ms(1051));
        assert_eq!(clock.schedule(0, start + ms(1052)), start + ms(1052));
        assert_eq!(clock.schedule(2, start + ms(1053)), start + ms(1053));
        assert_eq!(clock.schedule(3, start + ms(1300)), start + ms(1300));
    }

    #[test]
    fn packet_bunches_recover_without_a_full_delay_replay() {
        let start = Instant::now();
        let mut clock = MotionClock::default();
        for n in 0..10 {
            clock.schedule(1 + n * 2, start + ms(n as u64 * 2));
        }
        let burst = start + ms(94);
        let due: Vec<_> = (10..=47)
            .map(|n| clock.schedule(1 + n * 2, burst))
            .collect();
        assert_eq!(due[0], burst);
        assert!(due.windows(2).all(|p| p[0] <= p[1]));
        assert!(due.last().unwrap().duration_since(burst) >= ms(5));
        assert!(*due.last().unwrap() <= burst + RECOVERY_LIMIT);
        for n in 48..400 {
            let arrival = start + ms(n as u64 * 2);
            let due = clock.schedule(1 + n * 2, arrival);
            assert!(due >= arrival && due <= arrival + RECOVERY_LIMIT);
        }
        assert_eq!(clock.delay, BASE_DELAY);
    }

    #[test]
    fn repeated_network_stalls_do_not_force_a_thirty_hz_pointer() {
        let start = Instant::now();
        let mut clock = MotionClock::default();
        let mut last_post = start;
        for n in 0..1024u32 {
            let arrival = start + ms(u64::from(n / 32) * 32);
            let due = clock.schedule(n + 1, arrival);
            assert!(due <= arrival + BURST_LIMIT);
            if n > 96 {
                assert!(due.saturating_duration_since(last_post) <= ms(16));
            }
            last_post = due;
        }
        for n in 1024..2024u32 {
            clock.schedule(n + 1, start + ms(u64::from(n)));
        }
        assert_eq!(clock.delay, BASE_DELAY);
    }

    #[test]
    fn a_changed_network_baseline_does_not_leave_playback_in_catch_up_mode() {
        let start = Instant::now();
        let mut clock = MotionClock::default();
        for i in 0..50 {
            clock.schedule(i * 2 + 1, start + ms(i as u64 * 2));
        }
        for burst in 0..100u32 {
            let arrival = start + ms(140 + u64::from(burst) * 12);
            let mut due = Vec::new();
            for i in 0..6 {
                due.push(clock.schedule(101 + burst * 12 + i * 2, arrival));
            }
            if burst > 25 {
                assert!(due[5] - due[0] >= ms(5));
            }
        }
    }

    #[test]
    fn two_millisecond_arrival_bursts_recover_original_cadence() {
        let start = Instant::now();
        let mut clock = MotionClock::default();
        let mut due = Vec::new();
        for n in 0..1000u32 {
            let arrival = start + ms((n as u64).next_multiple_of(2));
            due.push(clock.schedule(n + 1, arrival));
        }
        assert!(due[1..].windows(2).all(|p| p[1] - p[0] == ms(1)));
    }
}
