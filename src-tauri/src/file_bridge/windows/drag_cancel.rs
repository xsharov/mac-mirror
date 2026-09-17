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
            GUITHREADINFO, GetGUIThreadInfo, GetWindowThreadProcessId, IsWindow, KillTimer,
            PostMessageW, SetTimer, WM_KEYDOWN, WM_KEYUP,
        },
    },
};

use super::WindowsFileEvent;
use crate::model::Edge;

pub(super) const DRAG_CANCEL_TIMER_ID: usize = 3;
const POLL_INTERVAL_MS: u32 = 16;
const CANCEL_TIMEOUT: Duration = Duration::from_secs(1);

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
}

#[derive(Clone, Copy)]
struct SourceCapture {
    window: HWND,
    thread_id: u32,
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
        self.request_from(SourceCapture::for_thread(0)?, edge, paths)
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
        if let Err(error) = post_escape(source.window) {
            self.stop_timer();
            return Err(error);
        }
        self.pending.replace(Some(PendingDrag {
            source,
            edge,
            paths,
            deadline: Instant::now() + CANCEL_TIMEOUT,
        }));
        Ok(())
    }

    pub(super) fn poll(&self) {
        self.poll_at(Instant::now(), SourceCapture::released);
    }

    fn poll_at(&self, now: Instant, released: impl FnOnce(SourceCapture) -> Result<bool, String>) {
        let mut slot = self.pending.borrow_mut();
        let Some(pending) = slot.as_ref() else {
            self.stop_timer();
            return;
        };
        let result = match released(pending.source) {
            Ok(true) => Ok(()),
            Ok(false) if now < pending.deadline => return,
            Ok(false) => {
                Err("source application did not cancel its drag within one second".to_owned())
            }
            Err(error) => Err(error),
        };
        let pending = slot.take().expect("pending source drag disappeared");
        self.stop_timer();
        match result {
            Ok(()) => {
                let _ = self.event_tx.send(WindowsFileEvent::DragStart {
                    edge: pending.edge,
                    paths: pending.paths,
                });
                let _ = self
                    .event_tx
                    .send(WindowsFileEvent::DragCancelled { edge: pending.edge });
            }
            Err(message) => {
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
        let window = capture_window(thread_id)?;
        if window.is_invalid() {
            return Err("source application no longer owns mouse capture".to_owned());
        }
        let thread_id = unsafe { GetWindowThreadProcessId(window, None) };
        if thread_id == 0 {
            return Err("source drag window no longer exists".to_owned());
        }
        Ok(Self { window, thread_id })
    }

    fn released(self) -> Result<bool, String> {
        if !unsafe { IsWindow(Some(self.window)) }.as_bool() {
            return Ok(true);
        }
        capture_window(self.thread_id).map(|window| window != self.window)
    }
}

fn capture_window(thread_id: u32) -> Result<HWND, String> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(thread_id, &mut info) }
        .map_err(|error| format!("could not inspect source drag thread: {error}"))?;
    Ok(info.hwndCapture)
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
