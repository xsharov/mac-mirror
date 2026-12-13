use std::time::{Duration, Instant};

use super::{
    Counter, Timing, diagnostics,
    protocol::{InputEvent, PointerEvent},
};

#[cfg(any(windows, test))]
pub(super) fn stamp(mut event: InputEvent, elapsed: Duration) -> InputEvent {
    if let InputEvent::Pointer(PointerEvent::Motion { time, .. }) = &mut event {
        *time = 1 + (elapsed.as_millis() % u128::from(u32::MAX)) as u32;
    }
    event
}

pub(super) fn source_interval(previous: u32, current: u32) -> Option<Duration> {
    if previous == 0 || current == 0 {
        return None;
    }
    let ms = current.wrapping_sub(previous) - u32::from(current < previous);
    (ms <= 16).then(|| Duration::from_millis(u64::from(ms)))
}

#[derive(Default)]
pub(super) struct UdpTiming {
    last_sequence: Option<u64>,
    last_motion: Option<(u32, Instant)>,
}

impl UdpTiming {
    pub(super) fn interrupt(&mut self) {
        self.last_motion = None;
    }

    pub(super) fn observe(&mut self, sequence: u64, event: InputEvent, received_at: Instant) {
        if let Some((source, arrival)) = self.interval(sequence, event, received_at) {
            let excess = arrival.saturating_sub(source);
            diagnostics::elapsed(Timing::MotionSourceGap, source);
            diagnostics::elapsed(Timing::MotionArrivalGap, arrival);
            diagnostics::elapsed(Timing::MotionExcessDelay, excess);
            if excess > Duration::from_millis(8) {
                diagnostics::count(Counter::MotionDelayed8ms);
            }
            if excess > Duration::from_millis(16) {
                diagnostics::count(Counter::MotionDelayed16ms);
            }
        }
    }

    fn interval(
        &mut self,
        sequence: u64,
        event: InputEvent,
        received_at: Instant,
    ) -> Option<(Duration, Duration)> {
        if let Some(previous) = self.last_sequence {
            if sequence <= previous {
                diagnostics::count(Counter::UdpOutOfOrder);
                self.interrupt();
                return None;
            }
            if sequence > previous.saturating_add(1) {
                diagnostics::count(Counter::UdpSequenceJumps);
                self.interrupt();
            }
        }
        self.last_sequence = Some(sequence);
        let InputEvent::Pointer(PointerEvent::Motion { time, .. }) = event else {
            self.interrupt();
            return None;
        };
        let (previous, arrival) = self.last_motion.replace((time, received_at))?;
        let source = source_interval(previous, time)?;
        let gap = received_at.checked_duration_since(arrival)?;
        (gap < Duration::from_millis(250)).then_some((source, gap))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn motion(time: u32) -> InputEvent {
        InputEvent::Pointer(PointerEvent::Motion {
            time,
            dx: 1.0,
            dy: -2.0,
        })
    }

    #[test]
    fn stamps_are_relative_to_the_handoff_and_wrap_without_emitting_zero() {
        let wrap = Duration::from_millis(u64::from(u32::MAX));
        assert_eq!(stamp(motion(0), Duration::ZERO), motion(1));
        assert_eq!(
            stamp(motion(0), wrap - Duration::from_millis(1)),
            motion(u32::MAX)
        );
        assert_eq!(stamp(motion(0), wrap), motion(1));
        assert_eq!(source_interval(u32::MAX, 1), Some(Duration::from_millis(1)));
        assert_eq!(source_interval(3, 3), Some(Duration::ZERO));
        assert_eq!(source_interval(3, 2), None);
        let button = InputEvent::Pointer(PointerEvent::Button {
            time: 0,
            button: 1,
            state: 1,
        });
        assert_eq!(stamp(button, wrap), button);
    }

    #[test]
    fn arrival_pause_and_immediate_burst_use_the_socket_times() {
        let mut timing = UdpTiming::default();
        let start = Instant::now();
        let end = start + Duration::from_micros(75_680);
        assert_eq!(timing.interval(1, motion(35), start), None);
        let (source, arrival) = timing.interval(2, motion(37), end).unwrap();
        assert_eq!(source, Duration::from_millis(2));
        assert_eq!(
            arrival.saturating_sub(source),
            Duration::from_micros(73_680)
        );
        let (source, arrival) = timing.interval(3, motion(39), end).unwrap();
        assert_eq!(arrival.saturating_sub(source), Duration::ZERO);
    }

    #[test]
    fn idle_legacy_and_sequence_discontinuities_break_the_chain() {
        let mut timing = UdpTiming::default();
        let base = Instant::now();
        for (sequence, time, offset) in [
            (1, 25, 0),
            (2, 0, 1),
            (3, 27, 2),
            (4, 57, 32),
            (6, 59, 34),
            (5, 58, 35),
            (7, 60, 36),
            (8, 61, 300),
        ] {
            assert!(
                timing
                    .interval(sequence, motion(time), base + Duration::from_millis(offset))
                    .is_none()
            );
        }
        let now = base + Duration::from_millis(301);
        assert!(timing.interval(9, motion(62), now).is_some());
        timing.interrupt();
        assert!(timing.interval(10, motion(63), now).is_none());
        let wheel = InputEvent::Pointer(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: 120,
        });
        assert!(timing.interval(11, wheel, now).is_none());
        assert!(timing.interval(12, motion(65), now).is_none());
    }
}
