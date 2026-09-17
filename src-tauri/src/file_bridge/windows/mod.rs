mod drag_cancel;
mod edge_drop;
mod native_clipboard;

use std::{
    path::PathBuf,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded, unbounded};
use thiserror::Error;
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, TranslateMessage,
        WM_CLIPBOARDUPDATE, WM_DISPLAYCHANGE, WM_TIMER,
    },
};

use crate::model::Edge;
use drag_cancel::DRAG_CANCEL_TIMER_ID;
use edge_drop::{DRAG_RELEASE_TIMER_ID, THREAD_WAKE_MESSAGE, WindowsHost, left_button_is_down};
use native_clipboard::{
    clipboard_state, read_clipboard_snapshot, set_clipboard_paths, validate_local_paths,
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const DRAG_RELEASE_LATCH_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn current_clipboard_state() -> Result<(u64, bool), String> {
    clipboard_state()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActiveEdges(u8);

impl ActiveEdges {
    pub const NONE: Self = Self(0);
    pub fn from_edges(edges: impl IntoIterator<Item = Edge>) -> Self {
        let mut result = Self::NONE;
        for edge in edges {
            result.0 |= edge_bit(edge);
        }
        result
    }

    pub const fn contains(self, edge: Edge) -> bool {
        self.0 & edge_bit(edge) != 0
    }

    pub(super) fn iter(self) -> impl Iterator<Item = Edge> {
        [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom]
            .into_iter()
            .filter(move |edge| self.contains(*edge))
    }
}

const fn edge_bit(edge: Edge) -> u8 {
    match edge {
        Edge::Left => 1,
        Edge::Right => 2,
        Edge::Top => 4,
        Edge::Bottom => 8,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsFileEvent {
    ClipboardPaths {
        generation: u64,
        paths: Vec<PathBuf>,
    },
    DragStart {
        edge: Edge,
        paths: Vec<PathBuf>,
    },
    DragCancelled {
        edge: Edge,
    },
    DragButtonReleased {
        transfer_id: String,
    },
    Failure {
        context: &'static str,
        edge: Option<Edge>,
        message: String,
    },
}

#[derive(Debug, Error)]
pub enum WindowsFileBridgeError {
    #[error("failed to start Windows file bridge: {0}")]
    ThreadSpawn(#[source] std::io::Error),
    #[error("failed to initialize Windows file bridge: {0}")]
    Initialization(String),
    #[error("Windows file bridge stopped")]
    WorkerStopped,
    #[error("Windows file bridge command timed out")]
    CommandTimeout,
    #[error("invalid filesystem selection: {0}")]
    InvalidPaths(String),
    #[error("Windows API call failed during {context}: {message}")]
    Native {
        context: &'static str,
        message: String,
    },
}

pub struct WindowsFileBridge {
    command_tx: Sender<Command>,
    event_rx: Receiver<WindowsFileEvent>,
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl WindowsFileBridge {
    pub fn start(active_edges: ActiveEdges) -> Result<Self, WindowsFileBridgeError> {
        let (command_tx, command_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let (ready_tx, ready_rx) = bounded(1);
        let worker = thread::Builder::new()
            .name("windows-file-bridge".to_owned())
            .spawn(move || run_worker(active_edges, command_rx, event_tx, ready_tx))
            .map_err(WindowsFileBridgeError::ThreadSpawn)?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                command_tx,
                event_rx,
                thread_id,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(WindowsFileBridgeError::Initialization(error))
            }
            Err(_) => {
                let _ = worker.join();
                Err(WindowsFileBridgeError::WorkerStopped)
            }
        }
    }

    pub fn configure_edges(&self, active_edges: ActiveEdges) -> Result<(), WindowsFileBridgeError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.enqueue(Command::ConfigureEdges(active_edges, reply_tx))?;
        receive_reply(reply_rx)
    }

    pub fn scan_clipboard(&self) -> Result<(), WindowsFileBridgeError> {
        self.enqueue(Command::ScanClipboard)
    }

    pub fn set_clipboard_paths(
        &self,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<(), WindowsFileBridgeError> {
        let paths = validate_local_paths(paths.into_iter().collect())
            .map_err(WindowsFileBridgeError::InvalidPaths)?;
        let (reply_tx, reply_rx) = bounded(1);
        self.enqueue(Command::SetClipboardPaths(paths, reply_tx))?;
        receive_reply(reply_rx)
    }

    pub fn arm_drag_release_latch(&self, transfer_id: &str) -> Result<(), WindowsFileBridgeError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.enqueue(Command::ArmDragReleaseLatch(
            transfer_id.to_owned(),
            reply_tx,
        ))?;
        receive_reply(reply_rx)
    }

    pub fn cancel_drag_release_latch(
        &self,
        transfer_id: &str,
    ) -> Result<(), WindowsFileBridgeError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.enqueue(Command::CancelDragReleaseLatch(
            transfer_id.to_owned(),
            reply_tx,
        ))?;
        receive_reply(reply_rx)
    }

    pub fn try_recv(&self) -> Result<Option<WindowsFileEvent>, WindowsFileBridgeError> {
        match self.event_rx.try_recv() {
            Ok(event) => Ok(Some(event)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(WindowsFileBridgeError::WorkerStopped),
        }
    }

    fn enqueue(&self, command: Command) -> Result<(), WindowsFileBridgeError> {
        self.command_tx
            .send(command)
            .map_err(|_| WindowsFileBridgeError::WorkerStopped)?;
        unsafe { PostThreadMessageW(self.thread_id, THREAD_WAKE_MESSAGE, WPARAM(0), LPARAM(0)) }
            .map_err(|error| WindowsFileBridgeError::Native {
                context: "wake worker",
                message: error.to_string(),
            })
    }
}

impl Drop for WindowsFileBridge {
    fn drop(&mut self) {
        let (reply_tx, reply_rx) = bounded(1);
        if self.command_tx.send(Command::Shutdown(reply_tx)).is_ok() {
            let _ = unsafe {
                PostThreadMessageW(self.thread_id, THREAD_WAKE_MESSAGE, WPARAM(0), LPARAM(0))
            };
            let _ = reply_rx.recv_timeout(COMMAND_TIMEOUT);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn receive_reply(reply_rx: Receiver<Result<(), String>>) -> Result<(), WindowsFileBridgeError> {
    match reply_rx.recv_timeout(COMMAND_TIMEOUT) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(message)) => Err(WindowsFileBridgeError::Native {
            context: "worker command",
            message,
        }),
        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
            Err(WindowsFileBridgeError::CommandTimeout)
        }
        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
            Err(WindowsFileBridgeError::WorkerStopped)
        }
    }
}

enum Command {
    ConfigureEdges(ActiveEdges, Sender<Result<(), String>>),
    ScanClipboard,
    SetClipboardPaths(Vec<PathBuf>, Sender<Result<(), String>>),
    ArmDragReleaseLatch(String, Sender<Result<(), String>>),
    CancelDragReleaseLatch(String, Sender<Result<(), String>>),
    Shutdown(Sender<()>),
}

fn run_worker(
    active_edges: ActiveEdges,
    command_rx: Receiver<Command>,
    event_tx: Sender<WindowsFileEvent>,
    ready_tx: Sender<Result<u32, String>>,
) {
    let mut worker = match Worker::new(active_edges, event_tx) {
        Ok(worker) => worker,
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };
    let thread_id = unsafe { GetCurrentThreadId() };
    if ready_tx.send(Ok(thread_id)).is_err() {
        return;
    }
    worker.scan_clipboard();
    loop {
        let mut message = MSG::default();
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == -1 {
            worker.failure(
                "message loop",
                windows::core::Error::from_thread().to_string(),
            );
            break;
        }
        if result.0 == 0 {
            break;
        }
        match message.message {
            THREAD_WAKE_MESSAGE => {
                if !worker.process_commands(&command_rx) {
                    break;
                }
            }
            WM_TIMER if message.wParam.0 == DRAG_RELEASE_TIMER_ID => {
                worker.poll_drag_release_latch();
            }
            WM_TIMER if message.wParam.0 == DRAG_CANCEL_TIMER_ID => {
                worker.host.poll_drag_handoff();
            }
            WM_TIMER => {
                if !worker.process_commands(&command_rx) {
                    break;
                }
            }
            WM_CLIPBOARDUPDATE => worker.scan_clipboard(),
            WM_DISPLAYCHANGE => worker.refresh_edge_windows(),
            _ => unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            },
        }
    }
}

struct Worker {
    host: WindowsHost,
    active_edges: ActiveEdges,
    event_tx: Sender<WindowsFileEvent>,
    suppress_clipboard: Option<u64>,
    drag_release_latch: DragReleaseLatch,
}

impl Worker {
    fn new(active_edges: ActiveEdges, event_tx: Sender<WindowsFileEvent>) -> Result<Self, String> {
        let host = WindowsHost::new(active_edges, &event_tx)?;
        Ok(Self {
            host,
            active_edges,
            event_tx,
            suppress_clipboard: None,
            drag_release_latch: DragReleaseLatch::default(),
        })
    }

    fn process_commands(&mut self, command_rx: &Receiver<Command>) -> bool {
        loop {
            match command_rx.try_recv() {
                Ok(Command::ConfigureEdges(edges, reply)) => {
                    let result = self.host.configure_edges(edges, &self.event_tx);
                    if result.is_ok() {
                        self.active_edges = edges;
                    }
                    let _ = reply.send(result);
                }
                Ok(Command::ScanClipboard) => self.scan_clipboard(),
                Ok(Command::SetClipboardPaths(paths, reply)) => {
                    let result = set_clipboard_paths(self.host.controller(), &paths);
                    let result = result.map(|generation| {
                        self.suppress_clipboard = Some(generation);
                    });
                    let _ = reply.send(result);
                }
                Ok(Command::ArmDragReleaseLatch(transfer_id, reply)) => {
                    let result = self.arm_drag_release_latch(transfer_id);
                    let _ = reply.send(result);
                }
                Ok(Command::CancelDragReleaseLatch(transfer_id, reply)) => {
                    self.cancel_drag_release_latch(&transfer_id);
                    let _ = reply.send(Ok(()));
                }
                Ok(Command::Shutdown(reply)) => {
                    let _ = reply.send(());
                    return false;
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    fn refresh_edge_windows(&mut self) {
        if let Err(message) = self.host.configure_edges(self.active_edges, &self.event_tx) {
            self.failure("refresh edge windows", message);
        }
    }

    fn arm_drag_release_latch(&mut self, transfer_id: String) -> Result<(), String> {
        crate::diagnostics::event(
            "win.release_latch_armed",
            serde_json::json!({"transfer_id":transfer_id, "left_button_down":left_button_is_down()}),
        );
        self.drag_release_latch.arm(transfer_id, Instant::now());
        if let Err(error) = self.host.start_drag_release_polling() {
            self.drag_release_latch.clear();
            return Err(error);
        }
        self.poll_drag_release_latch();
        Ok(())
    }

    fn cancel_drag_release_latch(&mut self, transfer_id: &str) {
        if self.drag_release_latch.cancel(transfer_id) {
            self.host.stop_drag_release_polling();
        }
    }

    fn poll_drag_release_latch(&mut self) {
        match self
            .drag_release_latch
            .poll(Instant::now(), left_button_is_down())
        {
            DragReleasePoll::Released(transfer_id) => {
                crate::diagnostics::event(
                    "win.drag_button_released",
                    serde_json::json!({"transfer_id":transfer_id}),
                );
                self.host.stop_drag_release_polling();
                let _ = self
                    .event_tx
                    .send(WindowsFileEvent::DragButtonReleased { transfer_id });
            }
            DragReleasePoll::TimedOut => {
                crate::diagnostics::event(
                    "win.release_latch_timeout",
                    serde_json::json!({"left_button_down":left_button_is_down()}),
                );
                self.host.stop_drag_release_polling();
            }
            DragReleasePoll::Idle => {
                self.host.stop_drag_release_polling();
            }
            DragReleasePoll::Waiting => {}
        }
    }

    fn scan_clipboard(&mut self) {
        match read_clipboard_snapshot() {
            Ok(snapshot) => {
                if self.suppress_clipboard == Some(snapshot.generation) {
                    self.suppress_clipboard = None;
                    return;
                }
                self.suppress_clipboard = None;
                if let Some(paths) = snapshot.paths {
                    let _ = self.event_tx.send(WindowsFileEvent::ClipboardPaths {
                        generation: snapshot.generation,
                        paths,
                    });
                }
            }
            Err(message) => self.failure("read clipboard", message),
        }
    }

    fn failure(&self, context: &'static str, message: String) {
        let _ = self.event_tx.send(WindowsFileEvent::Failure {
            context,
            edge: None,
            message,
        });
    }
}

#[derive(Default)]
struct DragReleaseLatch {
    pending: Option<PendingDragRelease>,
}

struct PendingDragRelease {
    transfer_id: String,
    deadline: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum DragReleasePoll {
    Idle,
    Waiting,
    Released(String),
    TimedOut,
}

impl DragReleaseLatch {
    fn arm(&mut self, transfer_id: String, now: Instant) {
        self.pending = Some(PendingDragRelease {
            transfer_id,
            deadline: now + DRAG_RELEASE_LATCH_TIMEOUT,
        });
    }

    fn cancel(&mut self, transfer_id: &str) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.transfer_id == transfer_id)
        {
            self.pending = None;
            true
        } else {
            false
        }
    }

    fn clear(&mut self) {
        self.pending = None;
    }

    fn poll(&mut self, now: Instant, left_button_down: bool) -> DragReleasePoll {
        let Some(pending) = self.pending.as_ref() else {
            return DragReleasePoll::Idle;
        };
        if now >= pending.deadline {
            self.pending = None;
            return DragReleasePoll::TimedOut;
        }
        if left_button_down {
            return DragReleasePoll::Waiting;
        }
        let pending = self.pending.take().expect("pending latch disappeared");
        DragReleasePoll::Released(pending.transfer_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_edges_tracks_each_edge() {
        let edges = ActiveEdges::from_edges([Edge::Left, Edge::Bottom]);
        assert!(edges.contains(Edge::Left));
        assert!(edges.contains(Edge::Bottom));
        assert!(!edges.contains(Edge::Right));
        assert!(!edges.contains(Edge::Top));
    }

    #[test]
    fn drag_release_latch_emits_once_after_button_up() {
        let now = Instant::now();
        let mut latch = DragReleaseLatch::default();
        latch.arm("transfer-1".to_owned(), now);
        assert_eq!(latch.poll(now, true), DragReleasePoll::Waiting);
        assert_eq!(
            latch.poll(now + Duration::from_millis(1), false),
            DragReleasePoll::Released("transfer-1".to_owned())
        );
        assert_eq!(latch.poll(now, false), DragReleasePoll::Idle);
    }

    #[test]
    fn drag_release_latch_only_cancels_the_matching_transfer() {
        let now = Instant::now();
        let mut latch = DragReleaseLatch::default();
        latch.arm("transfer-1".to_owned(), now);
        assert!(!latch.cancel("transfer-2"));
        assert_eq!(latch.poll(now, true), DragReleasePoll::Waiting);
        assert!(latch.cancel("transfer-1"));
        assert_eq!(latch.poll(now, false), DragReleasePoll::Idle);
    }

    #[test]
    fn drag_release_latch_clears_on_timeout() {
        let now = Instant::now();
        let mut latch = DragReleaseLatch::default();
        latch.arm("transfer-1".to_owned(), now);
        assert_eq!(
            latch.poll(now + DRAG_RELEASE_LATCH_TIMEOUT, false),
            DragReleasePoll::TimedOut
        );
        assert_eq!(latch.poll(now, false), DragReleasePoll::Idle);
    }
}
