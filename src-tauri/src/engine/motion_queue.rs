use input_event::{Event, PointerEvent::Motion};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use super::{Counter, EmulationHandle, EmulationRequest, Gauge, diagnostics, tokio_mpsc};

#[path = "motion_clock.rs"]
mod clock;
use clock::MotionClock;

const MAX_BATCH: usize = 16;
const MAX_PENDING: usize = 96;
const POST_INTERVAL: Duration = Duration::from_millis(2);

struct Move {
    time: u32,
    dx: f64,
    dy: f64,
    handle: EmulationHandle,
    queued_at: Instant,
    due: Instant,
}

pub(super) struct MotionQueue {
    rx: tokio_mpsc::UnboundedReceiver<EmulationRequest>,
    clock: MotionClock,
    moves: VecDeque<Move>,
    pending: Option<EmulationRequest>,
    last_post: Option<Instant>,
    last_arrival: Option<Instant>,
    path: Vec<(f64, f64)>,
}

impl MotionQueue {
    pub(super) fn new(rx: tokio_mpsc::UnboundedReceiver<EmulationRequest>) -> Self {
        Self {
            rx,
            clock: MotionClock::default(),
            moves: VecDeque::with_capacity(MAX_PENDING),
            pending: None,
            last_post: None,
            last_arrival: None,
            path: Vec::with_capacity(MAX_BATCH),
        }
    }

    pub(super) fn path(&self) -> &[(f64, f64)] {
        &self.path
    }

    pub(super) fn last_arrival(&self) -> Option<Instant> {
        self.last_arrival
    }

    fn reset(&mut self) {
        self.clock = MotionClock::default();
        self.last_post = None;
        self.last_arrival = None;
    }

    fn stage(&mut self, request: EmulationRequest) {
        if let EmulationRequest::Consume(Event::Pointer(Motion { time, dx, dy }), handle, queued_at) =
            request
            && !(time == 0 && dx == 0.0 && dy == 0.0)
            && self.moves.back().is_none_or(|last| last.handle == handle)
        {
            let due = self.clock.schedule(time, queued_at);
            diagnostics::elapsed(
                super::Timing::MotionPlayout,
                due.saturating_duration_since(queued_at),
            );
            self.moves.push_back(Move {
                time,
                dx,
                dy,
                handle,
                queued_at,
                due,
            });
        } else {
            self.pending = Some(request);
        }
    }

    #[cfg(test)]
    async fn recv(&mut self, pace: bool) -> Option<EmulationRequest> {
        self.recv_until(pace, None).await
    }

    pub(super) async fn recv_until(
        &mut self,
        pace: bool,
        tick: Option<Instant>,
    ) -> Option<EmulationRequest> {
        self.path.clear();
        loop {
            if self.moves.is_empty() {
                if let Some(request) = self.pending.take() {
                    self.reset();
                    return Some(request);
                }
                let request = if pace && let Some(at) = tick {
                    tokio::select! {
                        biased;
                        event = self.rx.recv() => event?,
                        _ = tokio::time::sleep_until(at.into()) => return Some(EmulationRequest::MotionTick),
                    }
                } else {
                    self.rx.recv().await?
                };
                if !pace {
                    self.reset();
                    return Some(request);
                }
                self.stage(request);
                if self.moves.is_empty() {
                    continue;
                }
            }
            while self.pending.is_none() && self.moves.len() < MAX_PENDING {
                let Ok(request) = self.rx.try_recv() else {
                    break;
                };
                self.stage(request);
            }
            let first = self.moves.front()?;
            let now = tokio::time::Instant::now().into_std();
            let flush = !pace
                || self.pending.is_some()
                || self.moves.len() >= MAX_PENDING
                || self.rx.is_closed()
                || first.time == 0;
            let deadline = if first.due == first.queued_at {
                first.due
            } else {
                self.last_post
                    .map_or(first.due, |post| first.due.max(post + POST_INTERVAL))
                    .min(first.due + Duration::from_millis(1))
                    .min(first.queued_at + clock::BURST_LIMIT)
            };
            if flush || deadline <= now {
                if pace && first.time != 0 && deadline <= now {
                    diagnostics::elapsed(
                        super::Timing::MotionDeadlineLate,
                        now.saturating_duration_since(deadline),
                    );
                }
                return self.pop(now, flush);
            }
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline.into()) => {},
                event = self.rx.recv() => {
                    if let Some(event) = event {
                        self.stage(event);
                    }
                }
            }
        }
    }

    fn pop(&mut self, now: Instant, flush: bool) -> Option<EmulationRequest> {
        let Move {
            mut time,
            mut dx,
            mut dy,
            handle,
            queued_at,
            ..
        } = self.moves.pop_front()?;
        self.last_arrival = Some(queued_at);
        self.path.push((dx, dy));
        while self.path.len() < MAX_BATCH
            && let Some(next) = self.moves.front()
            && (flush || next.due <= now)
            && compatible(dx, next.dx)
            && compatible(dy, next.dy)
        {
            time = next.time;
            dx += next.dx;
            dy += next.dy;
            self.last_arrival = Some(next.queued_at);
            self.path.push((next.dx, next.dy));
            self.moves.pop_front();
            diagnostics::pending(Gauge::Emulation, -1);
            diagnostics::count(Counter::MotionCoalesced);
        }
        self.last_post = Some(now);
        Some(EmulationRequest::Consume(
            Event::Pointer(Motion { time, dx, dy }),
            handle,
            queued_at,
        ))
    }
}

fn compatible(a: f64, b: f64) -> bool {
    (a + b).is_finite() && (a == 0.0 || b == 0.0 || a.is_sign_positive() == b.is_sign_positive())
}

#[cfg(test)]
mod tests {

    use input_event::{BTN_LEFT, KeyboardEvent, PointerEvent};
    use tokio::sync::oneshot;

    use super::*;
    use crate::engine::pointer_motion::{Bounds, Point, PointerMotion};
    use crate::model::Edge;

    fn motion(time: u32, dx: f64, dy: f64) -> Event {
        Event::Pointer(Motion { time, dx, dy })
    }

    fn queued(event: Event, handle: EmulationHandle) -> EmulationRequest {
        EmulationRequest::Consume(event, handle, now())
    }

    async fn next(queue: &mut MotionQueue) -> (Event, EmulationHandle) {
        let Some(EmulationRequest::Consume(event, handle, _)) = queue.recv(true).await else {
            panic!("expected input");
        };
        (event, handle)
    }

    #[tokio::test]
    async fn single_motion_does_not_wait_and_a_stall_drains_in_bounded_batches() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        let first = motion(1, 0.5, -0.25);
        tx.send(queued(first, 7)).unwrap();
        assert_eq!(next(&mut queue).await, (first, 7));
        for time in 2..=45 {
            tx.send(queued(motion(time, 0.5, -0.25), 7)).unwrap();
        }
        drop(tx);
        assert_eq!(next(&mut queue).await, (motion(17, 8.0, -4.0), 7));
        assert_eq!(queue.path(), &[(0.5, -0.25); 16]);
        assert_eq!(next(&mut queue).await, (motion(33, 8.0, -4.0), 7));
        assert_eq!(next(&mut queue).await, (motion(45, 6.0, -3.0), 7));
        assert!(queue.recv(true).await.is_none());
    }

    fn now() -> Instant {
        tokio::time::Instant::now().into_std()
    }

    #[tokio::test(start_paused = true)]
    async fn a_prediction_tick_requires_an_empty_queue_and_paced_motion() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        let at = now() + Duration::from_millis(16);
        assert!(matches!(
            queue.recv_until(true, Some(at)).await,
            Some(EmulationRequest::MotionTick)
        ));
        assert_eq!(now(), at);
        let idle = motion(0, 0., 0.);
        tx.send(queued(motion(40, 2., 0.), 1)).unwrap();
        tx.send(queued(idle, 1)).unwrap();
        assert!(
            matches!(queue.recv_until(true, Some(at)).await, Some(EmulationRequest::Consume(event, 1, _)) if event == motion(40, 2., 0.))
        );
        assert_eq!(queue.path(), &[(2., 0.)]);
        assert_eq!(queue.last_arrival(), Some(at));
        assert!(
            matches!(queue.recv_until(true, Some(at)).await, Some(EmulationRequest::Consume(event, 1, _)) if event == idle)
        );
        assert!(queue.path().is_empty());
        assert!(queue.last_arrival().is_none());
        let mut dragging = Box::pin(queue.recv_until(false, Some(at)));
        assert!(futures::poll!(&mut dragging).is_pending());
        drop(tx);
        assert!(dragging.await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn steady_input_preserves_the_last_step_and_never_delays_a_button() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        let start = now();
        let send = |time| {
            tx.send(EmulationRequest::Consume(motion(time, 1., 1.), 1, now()))
                .unwrap()
        };
        send(100);
        assert_eq!(next(&mut queue).await, (motion(100, 1., 1.), 1));
        assert_eq!(now(), start);
        tokio::time::advance(Duration::from_millis(1)).await;
        send(101);
        let button = Event::Pointer(PointerEvent::Button {
            time: 0,
            button: BTN_LEFT,
            state: 1,
        });
        let mut pending = Box::pin(queue.recv(true));
        assert!(futures::poll!(&mut pending).is_pending());
        tx.send(queued(button, 1)).unwrap();
        assert!(matches!(
            pending.await,
            Some(EmulationRequest::Consume(
                Event::Pointer(Motion { time: 101, .. }),
                1,
                _
            ))
        ));
        assert_eq!(next(&mut queue).await, (button, 1));
        assert_eq!(now() - start, Duration::from_millis(1));
        send(102);
        send(103);
        for time in 102..=103 {
            assert!(
                matches!(queue.recv(false).await, Some(EmulationRequest::Consume(Event::Pointer(Motion{time:t,..}),1,_)) if t==time)
            );
            assert!(queue.path().is_empty());
        }
        send(104);
        assert_eq!(next(&mut queue).await, (motion(104, 1., 1.), 1));
        tokio::time::advance(Duration::from_millis(2)).await;
        send(106);
        assert_eq!(next(&mut queue).await, (motion(106, 1., 1.), 1));
        assert!(now() - start <= Duration::from_millis(7));
    }

    #[tokio::test(start_paused = true)]
    async fn late_burst_is_spread_over_several_posts_with_no_drift() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        let send = |time| {
            tx.send(EmulationRequest::Consume(
                motion(time, 1.25, -0.5),
                4,
                now(),
            ))
            .unwrap()
        };
        send(1);
        next(&mut queue).await;
        tokio::time::advance(Duration::from_micros(75_680)).await;
        let burst = now();
        for i in 1..=38 {
            send(1 + i * 2);
        }
        let mut posts = 0;
        let mut sum = (0., 0.);
        while sum.0 < 47.5 {
            let (Event::Pointer(Motion { dx, dy, .. }), 4) = next(&mut queue).await else {
                panic!()
            };
            sum.0 += dx;
            sum.1 += dy;
            posts += 1;
        }
        assert_eq!(sum, (47.5, -19.));
        assert!(posts >= 4);
        assert!((Duration::from_millis(5)..=Duration::from_millis(12)).contains(&(now() - burst)));
    }

    #[tokio::test(start_paused = true)]
    async fn direction_changes_do_not_build_a_timing_backlog() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        let start = now();
        for n in 0..400 {
            let at = start + Duration::from_millis(n);
            if now() < at {
                tokio::time::advance(at - now()).await;
            }
            let dx = if n % 2 == 0 { 1. } else { -1. };
            let step = motion(1 + n as u32, dx, 0.);
            tx.send(EmulationRequest::Consume(step, 3, at)).unwrap();
            assert_eq!(next(&mut queue).await, (step, 3));
            assert!(now() - at <= Duration::from_millis(5));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reversal_cannot_hide_a_return_edge() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        for (t, dx) in [(1, 2.0), (2, 1.0), (3, -9.0)] {
            tx.send(queued(motion(t, dx, 0.0), 1)).unwrap();
        }
        let mut pointer = PointerMotion::default();
        pointer.enter(Edge::Right);
        let display = Bounds {
            origin: Point { x: 0.0, y: 0.0 },
            width: 1440.0,
            height: 2560.0,
        };
        let start = Point { x: 1437.0, y: 10.0 };
        assert_eq!(next(&mut queue).await, (motion(1, 2., 0.), 1));
        assert_eq!(
            pointer
                .advance_path(start, queue.path(), &[display])
                .unwrap()
                .x,
            1439.
        );
        assert!(!pointer.returning());
        assert_eq!(next(&mut queue).await, (motion(2, 1., 0.), 1));
        pointer.advance_path(start, queue.path(), &[display]);
        assert!(pointer.returning());
        assert_eq!(next(&mut queue).await, (motion(3, -9.0, 0.0), 1));
    }

    #[tokio::test]
    async fn buttons_scroll_keys_and_session_boundaries_stay_in_order() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        let step = motion(1, 1.0, 1.0);
        let inputs = [
            (step, 1),
            (
                Event::Pointer(PointerEvent::Button {
                    time: 2,
                    button: BTN_LEFT,
                    state: 1,
                }),
                1,
            ),
            (step, 1),
            (
                Event::Pointer(PointerEvent::AxisDiscrete120 {
                    axis: 0,
                    value: 120,
                }),
                1,
            ),
            (step, 1),
            (
                Event::Keyboard(KeyboardEvent::Key {
                    time: 3,
                    key: 30,
                    state: 1,
                }),
                1,
            ),
            (step, 1),
            (step, 2),
        ];
        for (event, handle) in inputs {
            tx.send(queued(event, handle)).unwrap();
        }
        tx.send(EmulationRequest::Destroy(2, oneshot::channel().0))
            .unwrap();
        tx.send(EmulationRequest::Create(
            3,
            Edge::Left,
            oneshot::channel().0,
        ))
        .unwrap();
        tx.send(queued(step, 3)).unwrap();
        drop(tx);
        for expected in inputs {
            assert_eq!(next(&mut queue).await, expected);
        }
        assert!(matches!(
            queue.recv(true).await,
            Some(EmulationRequest::Destroy(2, _))
        ));
        assert!(matches!(
            queue.recv(true).await,
            Some(EmulationRequest::Create(3, Edge::Left, _))
        ));
        assert_eq!(next(&mut queue).await, (step, 3));
        assert!(queue.recv(true).await.is_none());
    }
}
