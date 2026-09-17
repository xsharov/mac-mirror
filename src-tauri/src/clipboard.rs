use std::borrow::Cow;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arboard::{Clipboard, ImageData};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, bounded, unbounded};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::protocol::ClipboardPayload;

const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub enum ClipboardCommand {
    SetEnabled(bool),
    Apply(ClipboardPayload),
    ReadCurrent(Sender<Option<ClipboardPayload>>),
    Shutdown,
}

#[derive(Debug, Error)]
pub enum ClipboardError {
    #[error("failed to start clipboard worker: {0}")]
    ThreadSpawn(#[from] std::io::Error),
    #[error("failed to initialize clipboard: {0}")]
    Initialization(String),
    #[error("clipboard worker stopped")]
    WorkerStopped,
}

pub struct ClipboardService {
    command_tx: Sender<ClipboardCommand>,
    event_rx: Receiver<ClipboardPayload>,
    worker: Option<JoinHandle<()>>,
}

impl ClipboardService {
    pub fn start(enabled: bool) -> Result<Self, ClipboardError> {
        let (command_tx, command_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let (ready_tx, ready_rx) = bounded(1);
        let worker = thread::Builder::new()
            .name("clipboard-service".to_owned())
            .spawn(move || run_worker(enabled, command_rx, event_tx, ready_tx))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                command_tx,
                event_rx,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(ClipboardError::Initialization(error))
            }
            Err(_) => {
                let _ = worker.join();
                Err(ClipboardError::WorkerStopped)
            }
        }
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<(), ClipboardError> {
        self.send(ClipboardCommand::SetEnabled(enabled))
    }

    pub fn apply(&self, payload: ClipboardPayload) -> Result<(), ClipboardError> {
        self.send(ClipboardCommand::Apply(payload))
    }

    pub fn try_recv(&self) -> Result<Option<ClipboardPayload>, ClipboardError> {
        match self.event_rx.try_recv() {
            Ok(payload) => Ok(Some(payload)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(ClipboardError::WorkerStopped),
        }
    }

    pub fn read_current(&self) -> Result<Option<ClipboardPayload>, ClipboardError> {
        let (reply_tx, reply_rx) = bounded(1);
        self.send(ClipboardCommand::ReadCurrent(reply_tx))?;
        reply_rx
            .recv_timeout(Duration::from_secs(1))
            .map_err(|_| ClipboardError::WorkerStopped)
    }

    fn send(&self, command: ClipboardCommand) -> Result<(), ClipboardError> {
        self.command_tx
            .send(command)
            .map_err(|_| ClipboardError::WorkerStopped)
    }
}

impl Drop for ClipboardService {
    fn drop(&mut self) {
        let _ = self.command_tx.send(ClipboardCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct WorkerState {
    enabled: bool,
    last_seen: Option<[u8; 32]>,
    suppressed: Option<[u8; 32]>,
    last_poll: Instant,
}

fn run_worker(
    enabled: bool,
    command_rx: Receiver<ClipboardCommand>,
    event_tx: Sender<ClipboardPayload>,
    ready_tx: Sender<Result<(), String>>,
) {
    let mut clipboard = match Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(error) => {
            let _ = ready_tx.send(Err(error.to_string()));
            return;
        }
    };
    if ready_tx.send(Ok(())).is_err() {
        return;
    }

    let mut state = WorkerState {
        enabled,
        last_seen: None,
        suppressed: None,
        last_poll: Instant::now() - POLL_INTERVAL,
    };

    loop {
        if !state.enabled {
            match command_rx.recv() {
                Ok(command) => {
                    if handle_command(command, &mut clipboard, &mut state) {
                        continue;
                    }
                    return;
                }
                Err(_) => return,
            }
        }

        let timeout = POLL_INTERVAL.saturating_sub(state.last_poll.elapsed());
        match command_rx.recv_timeout(timeout) {
            Ok(command) => {
                if !handle_command(command, &mut clipboard, &mut state) {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        if state.enabled && state.last_poll.elapsed() >= POLL_INTERVAL {
            poll_clipboard(&mut clipboard, &event_tx, &mut state);
            state.last_poll = Instant::now();
        }
    }
}

fn handle_command(
    command: ClipboardCommand,
    clipboard: &mut Clipboard,
    state: &mut WorkerState,
) -> bool {
    match command {
        ClipboardCommand::SetEnabled(enabled) => {
            if state.enabled != enabled {
                state.enabled = enabled;
                state.last_seen = None;
                state.suppressed = None;
                state.last_poll = Instant::now() - POLL_INTERVAL;
            }
            true
        }
        ClipboardCommand::Apply(payload) => {
            if state.enabled {
                match apply_payload(clipboard, &payload) {
                    Ok(()) => {
                        let applied = read_payload(clipboard).unwrap_or(payload);
                        state.suppressed = Some(payload_hash(&applied));
                        state.last_seen = None;
                    }
                    Err(error) => log::warn!("failed to apply remote clipboard: {error}"),
                }
            }
            true
        }
        ClipboardCommand::ReadCurrent(reply) => {
            let _ = reply.send(read_payload(clipboard));
            true
        }
        ClipboardCommand::Shutdown => false,
    }
}

fn poll_clipboard(
    clipboard: &mut Clipboard,
    event_tx: &Sender<ClipboardPayload>,
    state: &mut WorkerState,
) {
    let Some(payload) = read_payload(clipboard) else {
        return;
    };
    let hash = payload_hash(&payload);
    if state.last_seen == Some(hash) {
        return;
    }
    state.last_seen = Some(hash);

    if state.suppressed == Some(hash) {
        state.suppressed = None;
        return;
    }
    state.suppressed = None;
    let _ = event_tx.send(payload);
}

fn read_payload(clipboard: &mut Clipboard) -> Option<ClipboardPayload> {
    if let Ok(text) = clipboard.get_text() {
        return Some(ClipboardPayload::Text(text));
    }
    let image = clipboard.get_image().ok()?;
    let width = u32::try_from(image.width).ok()?;
    let height = u32::try_from(image.height).ok()?;
    Some(ClipboardPayload::Image {
        width,
        height,
        rgba: image.bytes.into_owned(),
    })
}

fn apply_payload(clipboard: &mut Clipboard, payload: &ClipboardPayload) -> Result<(), String> {
    match payload {
        ClipboardPayload::Text(text) => clipboard.set_text(text.clone()).map_err(|e| e.to_string()),
        ClipboardPayload::Image {
            width,
            height,
            rgba,
        } => {
            let width = usize::try_from(*width).map_err(|_| "image width is too large")?;
            let height = usize::try_from(*height).map_err(|_| "image height is too large")?;
            let expected = width
                .checked_mul(height)
                .and_then(|pixels| pixels.checked_mul(4))
                .ok_or("image dimensions overflow")?;
            if rgba.len() != expected {
                return Err(format!(
                    "invalid RGBA payload length: expected {expected}, got {}",
                    rgba.len()
                ));
            }
            clipboard
                .set_image(ImageData {
                    width,
                    height,
                    bytes: Cow::Borrowed(rgba),
                })
                .map_err(|e| e.to_string())
        }
    }
}

fn payload_hash(payload: &ClipboardPayload) -> [u8; 32] {
    let mut hasher = Sha256::new();
    match payload {
        ClipboardPayload::Text(text) => {
            hasher.update([0]);
            hasher.update(text.as_bytes());
        }
        ClipboardPayload::Image {
            width,
            height,
            rgba,
        } => {
            hasher.update([1]);
            hasher.update(width.to_le_bytes());
            hasher.update(height.to_le_bytes());
            hasher.update(rgba);
        }
    }
    let digest = hasher.finalize();
    let mut hash = [0; 32];
    hash.copy_from_slice(&digest);
    hash
}
