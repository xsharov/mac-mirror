use std::{
    cell::RefCell,
    mem::size_of,
    path::PathBuf,
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{
        Input::KeyboardAndMouse::VK_ESCAPE,
        WindowsAndMessaging::{
            GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
            KillTimer, PostMessageW, SetTimer, WM_KEYDOWN, WM_KEYUP,
        },
    },
};

use super::WindowsFileEvent;
use crate::model::Edge;

pub(super) const DRAG_CANCEL_TIMER_ID: usize = 3;
const POLL_INTERVAL_MS: u32 = 16;
const CANCEL_TIMEOUT: Duration = Duration::from_secs(1);
const CANCEL_RETRY_INTERVAL: Duration = Duration::from_millis(100);

pub(super) struct DragHandoff {
    controller: HWND,
    event_tx: Sender<WindowsFileEvent>,
    pending: RefCell<Option<PendingDrag>>,
}

struct PendingDrag {
    source: SourceCapture,
    edge: Edge,
    paths: Vec<PathBuf>,
    deadline: Instant,
    next_attempt: Instant,
    attempts: u32,
}

#[derive(Clone, Copy)]
struct SourceCapture {
    window: HWND,
    thread_id: u32,
}

#[derive(Clone, Copy)]
enum SourceCaptureState {
    Captured,
    Released,
    Transferred(HWND),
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
        let source = SourceCapture::for_thread(0).inspect_err(|_| {
            crate::diagnostics::event(
                "win.cancel_source_unavailable",
                serde_json::json!({"edge": format!("{edge:?}"), "path_count": paths.len()}),
            );
        })?;
        self.request_from(source, edge, paths)
    }

    fn request_from(
        &self,
        source: SourceCapture,
        edge: Edge,
        paths: Vec<PathBuf>,
    ) -> Result<(), String> {
        if self.pending.borrow().is_some() {
            return Ok(());
        }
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
        let now = Instant::now();
        self.pending.replace(Some(PendingDrag {
            source,
            edge,
            paths,
            deadline: now + CANCEL_TIMEOUT,
            next_attempt: now,
            attempts: 0,
        }));
        crate::diagnostics::event(
            "win.cancel_queued",
            serde_json::json!({
                "edge": format!("{edge:?}"),
                "source_window": source.window.0 as usize,
                "source_thread": source.thread_id,
            }),
        );
        Ok(())
    }

    pub(super) fn poll(&self) {
        self.poll_at(Instant::now(), SourceCapture::state, |source| {
            post_escape(source.window)
        });
    }

    fn poll_at(
        &self,
        now: Instant,
        capture_state: impl FnOnce(SourceCapture) -> Result<SourceCaptureState, String>,
        cancel: impl FnOnce(SourceCapture) -> Result<(), String>,
    ) {
        let mut slot = self.pending.borrow_mut();
        let Some(pending) = slot.as_mut() else {
            self.stop_timer();
            return;
        };
        let result = match capture_state(pending.source) {
            Ok(SourceCaptureState::Released) => Ok(()),
            Ok(SourceCaptureState::Transferred(window)) => {
                crate::diagnostics::event(
                    "win.cancel_capture_transferred",
                    serde_json::json!({
                        "original_window": pending.source.window.0 as usize,
                        "current_window": window.0 as usize,
                        "source_thread": pending.source.thread_id,
                    }),
                );
                Err("source application transferred mouse capture before drag cancellation was confirmed".to_owned())
            }
            Ok(SourceCaptureState::Captured) if now >= pending.deadline => {
                Err("source application did not cancel its drag within one second".to_owned())
            }
            Ok(SourceCaptureState::Captured) if now < pending.next_attempt => return,
            Ok(SourceCaptureState::Captured) => {
                pending.attempts += 1;
                pending.next_attempt = now + CANCEL_RETRY_INTERVAL;
                crate::diagnostics::event(
                    "win.cancel_requested",
                    serde_json::json!({
                        "attempt": pending.attempts,
                        "source_window": pending.source.window.0 as usize,
                        "source_thread": pending.source.thread_id,
                    }),
                );
                match cancel(pending.source) {
                    Ok(()) => return,
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        };
        let pending = slot.take().expect("pending source drag disappeared");
        self.stop_timer();
        match result {
            Ok(()) => {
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
                        "source_window": pending.source.window.0 as usize,
                        "source_thread": pending.source.thread_id,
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

    fn stop_timer(&self) {
        let _ = unsafe { KillTimer(Some(self.controller), DRAG_CANCEL_TIMER_ID) };
    }
}

impl Drop for DragHandoff {
    fn drop(&mut self) {
        self.stop_timer();
    }
}

impl SourceCapture {
    fn for_thread(thread_id: u32) -> Result<Self, String> {
        let info = gui_thread_info(thread_id)?;
        let window = info.hwndCapture;
        crate::diagnostics::event(
            "win.source_capture",
            serde_json::json!({
                "query_thread": thread_id,
                "foreground_window": unsafe { GetForegroundWindow() }.0 as usize,
                "active_window": info.hwndActive.0 as usize,
                "focus_window": info.hwndFocus.0 as usize,
                "capture_window": window.0 as usize,
            }),
        );
        if window.is_invalid() {
            return Err("source application no longer owns mouse capture".to_owned());
        }
        let thread_id = unsafe { GetWindowThreadProcessId(window, None) };
        if thread_id == 0 {
            return Err("source drag window no longer exists".to_owned());
        }
        Ok(Self { window, thread_id })
    }

    fn state(self) -> Result<SourceCaptureState, String> {
        capture_window(self.thread_id).map(|window| {
            if window.is_invalid() {
                SourceCaptureState::Released
            } else if window == self.window {
                SourceCaptureState::Captured
            } else {
                SourceCaptureState::Transferred(window)
            }
        })
    }
}

fn capture_window(thread_id: u32) -> Result<HWND, String> {
    gui_thread_info(thread_id).map(|info| info.hwndCapture)
}

fn gui_thread_info(thread_id: u32) -> Result<GUITHREADINFO, String> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(thread_id, &mut info) }
        .map_err(|error| format!("could not inspect source drag thread: {error}"))?;
    Ok(info)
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
