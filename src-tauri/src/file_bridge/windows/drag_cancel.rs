use std::{
    cell::RefCell,
    path::PathBuf,
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::VK_ESCAPE,
        WindowsAndMessaging::{KillTimer, PostMessageW, SetTimer, WM_KEYDOWN, WM_KEYUP},
    },
};

#[path = "drag_source.rs"]
mod source;

use super::WindowsFileEvent;
use crate::model::Edge;
use source::{SourceCapture, SourceCaptureState};

pub(super) const DRAG_CANCEL_TIMER_ID: usize = 3;
const POLL_INTERVAL_MS: u32 = 16;
const SOURCE_TIMEOUT: Duration = Duration::from_millis(250);
const RELEASE_TIMEOUT: Duration = Duration::from_millis(150);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(1);
const CANCEL_RETRY_INTERVAL: Duration = Duration::from_millis(100);

pub(super) struct DragHandoff {
    controller: HWND,
    event_tx: Sender<WindowsFileEvent>,
    pending: RefCell<Option<PendingDrag>>,
}

struct PendingDrag {
    source: Option<SourceCapture>,
    edge: Edge,
    paths: Vec<PathBuf>,
    deadline: Instant,
    next_attempt: Instant,
    attempts: u32,
    left: bool,
}

impl DragHandoff {
    pub(super) fn new(controller: HWND, event_tx: Sender<WindowsFileEvent>) -> Self {
        Self {
            controller,
            event_tx,
            pending: RefCell::default(),
        }
    }

    pub(super) fn request(&self, edge: Edge, paths: Vec<PathBuf>) -> Result<(), String> {
        if self.pending.borrow().is_some() {
            return Ok(());
        }
        let source = SourceCapture::find()?;
        if unsafe {
            SetTimer(
                Some(self.controller),
                DRAG_CANCEL_TIMER_ID,
                POLL_INTERVAL_MS,
                None,
            )
        } == 0
        {
            return Err(format!(
                "could not monitor source drag cancellation: {}",
                windows::core::Error::from_thread()
            ));
        }
        self.queue(source, edge, paths, Instant::now());
        Ok(())
    }

    fn queue(&self, source: Option<SourceCapture>, edge: Edge, paths: Vec<PathBuf>, now: Instant) {
        self.pending.replace(Some(PendingDrag {
            source,
            edge,
            paths,
            deadline: now
                + if source.is_some() {
                    CANCEL_TIMEOUT
                } else {
                    SOURCE_TIMEOUT
                },
            next_attempt: now,
            attempts: 0,
            left: false,
        }));
        crate::diagnostics::event(
            if source.is_some() {
                "win.cancel_queued"
            } else {
                "win.drag_waiting_for_capture"
            },
            serde_json::json!({"edge": format!("{edge:?}"), "source_thread":source.map(|s|s.thread_id)}),
        );
    }

    pub(super) fn enter(&self) {
        if self
            .pending
            .borrow_mut()
            .take_if(|pending| pending.left)
            .is_some()
        {
            self.stop_timer();
            crate::diagnostics::event("win.drag_superseded", serde_json::json!({}));
        }
    }

    pub(super) fn leave(&self, edge: Edge) {
        let mut slot = self.pending.borrow_mut();
        let Some(pending) = slot.as_mut().filter(|p| p.edge == edge) else {
            return;
        };
        if pending.attempts == 0 {
            slot.take();
            self.stop_timer();
            crate::diagnostics::event(
                "win.drag_abandoned",
                serde_json::json!({"edge": format!("{edge:?}")}),
            );
        } else {
            pending.left = true;
            pending.deadline = pending.deadline.min(Instant::now() + RELEASE_TIMEOUT);
        }
    }

    pub(super) fn poll(&self) {
        self.poll_at(
            Instant::now(),
            SourceCapture::find,
            SourceCapture::state,
            |source| post_escape(source.window),
        );
    }

    fn poll_at(
        &self,
        now: Instant,
        discover: impl FnOnce() -> Result<Option<SourceCapture>, String>,
        capture_state: impl FnOnce(SourceCapture) -> Result<SourceCaptureState, String>,
        cancel: impl FnOnce(SourceCapture) -> Result<(), String>,
    ) {
        let mut slot = self.pending.borrow_mut();
        let Some(pending) = slot.as_mut() else {
            self.stop_timer();
            return;
        };
        let result = Self::advance(pending, now, discover, capture_state, cancel);
        if matches!(result, Ok(false)) {
            return;
        }
        let pending = slot.take().expect("pending source drag disappeared");
        self.stop_timer();
        match result {
            Ok(_) => {
                crate::diagnostics::event(
                    "win.cancel_confirmed",
                    serde_json::json!({"edge": format!("{:?}", pending.edge), "attempts": pending.attempts}),
                );
                let _ = self.event_tx.send(WindowsFileEvent::DragStart {
                    edge: pending.edge,
                    paths: pending.paths,
                });
                let _ = self
                    .event_tx
                    .send(WindowsFileEvent::DragCancelled { edge: pending.edge });
            }
            Err(message) => {
                crate::diagnostics::event(
                    "win.cancel_failed",
                    serde_json::json!({
                        "edge": format!("{:?}", pending.edge),
                        "source_thread": pending.source.map(|s|s.thread_id),
                        "attempts": pending.attempts,
                        "reason": message,
                    }),
                );
                let _ = self.event_tx.send(WindowsFileEvent::Failure {
                    context: "cancel local drag",
                    edge: Some(pending.edge),
                    message,
                });
            }
        }
    }

    fn advance(
        pending: &mut PendingDrag,
        now: Instant,
        discover: impl FnOnce() -> Result<Option<SourceCapture>, String>,
        capture_state: impl FnOnce(SourceCapture) -> Result<SourceCaptureState, String>,
        cancel: impl FnOnce(SourceCapture) -> Result<(), String>,
    ) -> Result<bool, String> {
        let source = if let Some(source) = pending.source {
            source
        } else {
            if now >= pending.deadline {
                crate::diagnostics::event(
                    "win.cancel_source_unavailable",
                    serde_json::json!({"edge":format!("{:?}",pending.edge)}),
                );
                return Err("source application did not acquire drag capture".to_owned());
            }
            let Some(source) = discover()? else {
                return Ok(false);
            };
            pending.source = Some(source);
            pending.deadline = now + CANCEL_TIMEOUT;
            crate::diagnostics::event(
                "win.drag_capture_resolved",
                serde_json::json!({"source_thread":source.thread_id}),
            );
            source
        };
        if pending.left && now >= pending.deadline {
            return Err("drag capture was not released after leaving the edge".to_owned());
        }
        match capture_state(source) {
            Ok(SourceCaptureState::Released) if pending.attempts == 0 => {
                Err("drag ended before cancellation was requested".to_owned())
            }
            Ok(SourceCaptureState::Released) => Ok(true),
            Ok(SourceCaptureState::Transferred(window)) => {
                crate::diagnostics::event(
                    "win.cancel_capture_transferred",
                    serde_json::json!({
                        "original_window": source.window.0 as usize,
                        "current_window": window.0 as usize,
                        "source_thread": source.thread_id,
                    }),
                );
                Err("source application transferred mouse capture before drag cancellation was confirmed".to_owned())
            }
            Ok(SourceCaptureState::Captured) if now >= pending.deadline => {
                Err("source application did not cancel its drag within one second".to_owned())
            }
            Ok(SourceCaptureState::Captured) if pending.left || now < pending.next_attempt => {
                Ok(false)
            }
            Ok(SourceCaptureState::Captured) => {
                pending.attempts += 1;
                pending.next_attempt = now + CANCEL_RETRY_INTERVAL;
                crate::diagnostics::event(
                    "win.cancel_requested",
                    serde_json::json!({
                        "attempt": pending.attempts,
                        "source_window": source.window.0 as usize,
                        "source_thread": source.thread_id,
                    }),
                );
                cancel(source)?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn stop_timer(&self) {
        let _ = unsafe { KillTimer(Some(self.controller), DRAG_CANCEL_TIMER_ID) };
    }
}

impl Drop for DragHandoff {
    fn drop(&mut self) {
        self.stop_timer();
    }
}

fn post_escape(window: HWND) -> Result<(), String> {
    let down = LPARAM(1 | (1 << 16));
    let up = LPARAM(down.0 | (1_u32 << 30) as isize | (1_u32 << 31) as isize);
    for (message, flags) in [(WM_KEYDOWN, down), (WM_KEYUP, up)] {
        unsafe { PostMessageW(Some(window), message, WPARAM(VK_ESCAPE.0 as usize), flags) }
            .map_err(|error| format!("could not post Escape to source drag window: {error}"))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "drag_cancel_tests.rs"]
mod tests;
