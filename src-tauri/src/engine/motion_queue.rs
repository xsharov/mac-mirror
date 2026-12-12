use input_event::{Event, PointerEvent::Motion};

use super::{Counter, EmulationHandle, EmulationRequest, Gauge, diagnostics, tokio_mpsc};

const MAX_BATCH: usize = 16;

pub(super) struct MotionQueue {
    rx: tokio_mpsc::UnboundedReceiver<EmulationRequest>,
    pending: Option<EmulationRequest>,
}

impl MotionQueue {
    pub(super) fn new(rx: tokio_mpsc::UnboundedReceiver<EmulationRequest>) -> Self {
        Self { rx, pending: None }
    }

    pub(super) async fn recv(&mut self) -> Option<EmulationRequest> {
        if self.pending.is_some() {
            return self.pending.take();
        }
        self.rx.recv().await
    }

    pub(super) fn coalesce(&mut self, event: Event, handle: EmulationHandle) -> Event {
        let Event::Pointer(Motion {
            mut time,
            mut dx,
            mut dy,
        }) = event
        else {
            return event;
        };
        for _ in 1..MAX_BATCH {
            let Ok(request) = self.rx.try_recv() else {
                break;
            };
            if let EmulationRequest::Consume(
                Event::Pointer(Motion {
                    time: t,
                    dx: x,
                    dy: y,
                }),
                next_handle,
                _,
            ) = request
                && handle == next_handle
                && compatible(dx, x)
                && compatible(dy, y)
            {
                time = t;
                dx += x;
                dy += y;
                diagnostics::pending(Gauge::Emulation, -1);
                diagnostics::count(Counter::MotionCoalesced);
            } else {
                self.pending = Some(request);
                break;
            }
        }
        Event::Pointer(Motion { time, dx, dy })
    }
}

fn compatible(a: f64, b: f64) -> bool {
    (a + b).is_finite() && (a == 0.0 || b == 0.0 || a.is_sign_positive() == b.is_sign_positive())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use input_event::{BTN_LEFT, KeyboardEvent, PointerEvent};
    use tokio::sync::oneshot;

    use super::*;
    use crate::engine::pointer_motion::{Bounds, Point, PointerMotion};
    use crate::model::Edge;

    fn motion(time: u32, dx: f64, dy: f64) -> Event {
        Event::Pointer(Motion { time, dx, dy })
    }

    fn queued(event: Event, handle: EmulationHandle) -> EmulationRequest {
        EmulationRequest::Consume(event, handle, Instant::now())
    }

    async fn next(queue: &mut MotionQueue) -> (Event, EmulationHandle) {
        let Some(EmulationRequest::Consume(event, handle, _)) = queue.recv().await else {
            panic!("expected input");
        };
        (queue.coalesce(event, handle), handle)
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
        assert_eq!(next(&mut queue).await, (motion(33, 8.0, -4.0), 7));
        assert_eq!(next(&mut queue).await, (motion(45, 6.0, -3.0), 7));
        assert!(queue.recv().await.is_none());
    }

    #[tokio::test]
    async fn reversal_cannot_hide_a_return_edge() {
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let mut queue = MotionQueue::new(rx);
        for (t, dx) in [(1, 2.0), (2, 1.0), (3, -9.0)] {
            tx.send(queued(motion(t, dx, 0.0), 1)).unwrap();
        }
        let (Event::Pointer(Motion { dx, dy, .. }), _) = next(&mut queue).await else {
            panic!("expected motion");
        };
        let mut pointer = PointerMotion::default();
        pointer.enter(Edge::Right);
        let display = Bounds {
            origin: Point { x: 0.0, y: 0.0 },
            width: 1440.0,
            height: 2560.0,
        };
        pointer.advance(Point { x: 1437.0, y: 10.0 }, dx, dy, true, &[display]);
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
            queue.recv().await,
            Some(EmulationRequest::Destroy(2, _))
        ));
        assert!(matches!(
            queue.recv().await,
            Some(EmulationRequest::Create(3, Edge::Left, _))
        ));
        assert_eq!(next(&mut queue).await, (step, 3));
        assert!(queue.recv().await.is_none());
    }
}
