use std::time::{Duration, Instant};

use super::{
    Counter, Timing, diagnostics,
    protocol::{InputEvent, PointerEvent},
};

#[cfg(any(windows, test))]
use super::protocol::KeyboardEvent;

pub(super) const MOTION_IDLE: InputEvent = InputEvent::Pointer(PointerEvent::Motion {
    time: 0,
    dx: 0.0,
    dy: 0.0,
});

pub(super) fn idle_deadline(event: InputEvent) -> Option<tokio::time::Instant> {
    match event {
        InputEvent::Pointer(PointerEvent::Motion { time, dx, dy })
            if time != 0 && (dx != 0.0 || dy != 0.0) =>
        {
            Some(tokio::time::Instant::now() + Duration::from_millis(9))
        }
        _ => None,
    }
}

pub(super) async fn wait_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(any(windows, test))]
pub(super) fn stamp(mut event: InputEvent, elapsed: Duration) -> InputEvent {
    if let InputEvent::Pointer(PointerEvent::Motion { time, .. })
    | InputEvent::Keyboard(KeyboardEvent::Key { time, .. }) = &mut event
    {
        *time = 1 + (elapsed.as_millis() % u128::from(u32::MAX)) as u32;
    }
    event
}

pub(super) fn source_interval(previous: u32, current: u32) -> Option<Duration> {
    let ms = elapsed_ms(previous, current)?;
    (ms <= 16).then(|| Duration::from_millis(u64::from(ms)))
}

pub(super) fn elapsed_ms(previous: u32, current: u32) -> Option<u32> {
    if previous == 0 || current == 0 {
        return None;
    }
    Some(current.wrapping_sub(previous) - u32::from(current < previous))
}

#[derive(Default)]
pub(super) struct KeyTiming {
    last: Option<(u32, Instant)>,
}

impl KeyTiming {
    pub(super) fn excess(&mut self, time: u32, now: Instant) -> Option<Duration> {
        let (previous, received) = self.last.replace((time, now))?;
        let step = elapsed_ms(previous, time)?;
        let interval = now.checked_duration_since(received)?;
        if step > 2000 || interval > Duration::from_secs(5) {
            return None;
        }
        Some(interval.saturating_sub(Duration::from_millis(u64::from(step))))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Arrival {
    pub read_at: Instant,
    pub kernel_wait: Option<Duration>,
}

#[cfg(test)]
impl From<Instant> for Arrival {
    fn from(read_at: Instant) -> Self {
        Self {
            read_at,
            kernel_wait: None,
        }
    }
}

#[derive(Debug, PartialEq)]
struct Interval {
    source: Duration,
    arrival: Duration,
    kernel_gap: Option<Duration>,
}

#[derive(Default)]
pub(super) struct UdpTiming {
    last_sequence: Option<u64>,
    last_motion: Option<(u32, Arrival)>,
}

impl UdpTiming {
    pub(super) fn interrupt(&mut self) {
        self.last_motion = None;
    }

    pub(super) fn observe(
        &mut self,
        sequence: u64,
        event: InputEvent,
        received: Arrival,
        dragging: bool,
    ) {
        if let Some(Interval {
            source,
            arrival,
            kernel_gap,
        }) = self.interval(sequence, event, received)
        {
            let excess = arrival.saturating_sub(source);
            diagnostics::count(Counter::MotionIntervals);
            diagnostics::elapsed(Timing::MotionSourceGap, source);
            diagnostics::elapsed(Timing::MotionArrivalGap, arrival);
            diagnostics::elapsed(Timing::MotionExcessDelay, excess);
            if excess > Duration::from_millis(8) {
                diagnostics::count(Counter::MotionDelayed8ms);
            }
            if excess.as_micros() > 16_000 {
                diagnostics::count(Counter::MotionDelayed16ms);
                let queued = received.read_at.elapsed();
                diagnostics::event(
                    "input.motion_gap",
                    serde_json::json!({
                        "sourceUs": source.as_micros(),
                        "readGapUs": arrival.as_micros(),
                        "excessUs": excess.as_micros(),
                        "kernelGapUs": kernel_gap.map(|gap| gap.as_micros()),
                        "kernelWaitUs": received.kernel_wait.map(|wait| wait.as_micros()),
                        "queueUs": queued.as_micros(),
                        "dragging": dragging,
                    }),
                );
            }
        }
    }

    fn interval(
        &mut self,
        sequence: u64,
        event: InputEvent,
        received: Arrival,
    ) -> Option<Interval> {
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
        let (previous, earlier) = self.last_motion.replace((time, received))?;
        let source = source_interval(previous, time)?;
        let arrival = received.read_at.checked_duration_since(earlier.read_at)?;
        let kernel_gap = earlier
            .kernel_wait
            .zip(received.kernel_wait)
            .and_then(|(before, after)| arrival.checked_add(before)?.checked_sub(after));
        (arrival <= Duration::from_secs(5)).then_some(Interval {
            source,
            arrival,
            kernel_gap,
        })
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

    #[tokio::test(start_paused = true)]
    async fn idle_deadline_tracks_only_stamped_motion_and_never_rearms_itself() {
        let start = tokio::time::Instant::now();
        let first = idle_deadline(motion(1)).unwrap();
        tokio::time::advance(Duration::from_millis(3)).await;
        let next = idle_deadline(motion(4)).unwrap();
        assert!(next > first);
        wait_until(Some(next)).await;
        assert_eq!(
            tokio::time::Instant::now() - start,
            Duration::from_millis(12)
        );
        assert_eq!(idle_deadline(MOTION_IDLE), None);
        assert_eq!(idle_deadline(motion(0)), None);
        assert_eq!(
            idle_deadline(InputEvent::Pointer(PointerEvent::Button {
                time: 4,
                button: 1,
                state: 1
            })),
            None
        );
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
    fn key_timing_excludes_typing_pauses_and_unstamped_peers() {
        let mut keys = KeyTiming::default();
        let at = Instant::now();
        let key = InputEvent::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: 57,
            state: 1,
        });
        assert_eq!(
            stamp(key, Duration::from_millis(32)),
            InputEvent::Keyboard(KeyboardEvent::Key {
                time: 33,
                key: 57,
                state: 1
            })
        );
        assert_eq!(keys.excess(0, at), None);
        assert_eq!(keys.excess(1, at), None);
        assert_eq!(
            keys.excess(81, at + Duration::from_millis(600)),
            Some(Duration::from_millis(520))
        );
        assert_eq!(
            keys.excess(200, at + Duration::from_millis(610)),
            Some(Duration::ZERO)
        );
        assert_eq!(keys.excess(5000, at + Duration::from_secs(6)), None);
    }

    #[test]
    fn arrival_pause_and_immediate_burst_use_the_socket_times() {
        let mut timing = UdpTiming::default();
        let start = Instant::now();
        let end = start + Duration::from_micros(75_680);
        assert_eq!(timing.interval(1, motion(35), start.into()), None);
        let Interval {
            source,
            arrival,
            kernel_gap,
        } = timing.interval(2, motion(37), end.into()).unwrap();
        assert_eq!(kernel_gap, None);
        assert_eq!(source, Duration::from_millis(2));
        assert_eq!(
            arrival.saturating_sub(source),
            Duration::from_micros(73_680)
        );
        let Interval {
            source, arrival, ..
        } = timing.interval(3, motion(39), end.into()).unwrap();
        assert_eq!(arrival.saturating_sub(source), Duration::ZERO);
    }

    #[test]
    fn separates_wifi_gaps_from_a_slow_socket_reader_using_both_kernel_waits() {
        let mut timing = UdpTiming::default();
        let base = Instant::now();
        let at = |read, wait| Arrival {
            read_at: base + Duration::from_millis(read),
            kernel_wait: Some(Duration::from_millis(wait)),
        };
        assert!(timing.interval(1, motion(1), at(4, 4)).is_none());
        let late_reader = timing.interval(2, motion(3), at(100, 98)).unwrap();
        assert_eq!(late_reader.kernel_gap, Some(Duration::from_millis(2)));
        let late_packet = timing.interval(3, motion(5), at(420, 1)).unwrap();
        assert_eq!(late_packet.kernel_gap, Some(Duration::from_millis(417)));
        assert_eq!(late_packet.arrival, Duration::from_millis(320));
        assert!(timing.interval(4, motion(7), at(6000, 0)).is_none());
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
            (8, 61, 5300),
        ] {
            assert!(
                timing
                    .interval(
                        sequence,
                        motion(time),
                        (base + Duration::from_millis(offset)).into()
                    )
                    .is_none()
            );
        }
        let now = base + Duration::from_millis(5301);
        assert!(timing.interval(9, motion(62), now.into()).is_some());
        timing.interrupt();
        assert!(timing.interval(10, motion(63), now.into()).is_none());
        let wheel = InputEvent::Pointer(PointerEvent::AxisDiscrete120 {
            axis: 0,
            value: 120,
        });
        assert!(timing.interval(11, wheel, now.into()).is_none());
        assert!(timing.interval(12, motion(65), now.into()).is_none());
    }
}
