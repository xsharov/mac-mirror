use std::borrow::Cow;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arboard::{Clipboard, ImageData};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, bounded, unbounded};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::file_bridge::{ClipboardContentKind, ClipboardObservation};
use crate::protocol::ClipboardPayload;

const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub enum ClipboardCommand {
    SetEnabled(bool),
    Apply(ClipboardPayload),
    Shutdown,
}

pub struct ClipboardEvent {
    pub payload: ClipboardPayload,
    pub observation: Option<ClipboardObservation>,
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
    event_rx: Receiver<ClipboardEvent>,
    pending: Option<ClipboardEvent>,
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
                pending: None,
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

    pub fn try_recv_latest(&mut self) -> Result<Option<ClipboardEvent>, ClipboardError> {
        loop {
            match self.event_rx.try_recv() {
                Ok(payload) => self.pending = Some(payload),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err(ClipboardError::WorkerStopped),
            }
        }
        Ok(take_current(
            &mut self.pending,
            crate::file_bridge::clipboard_matches,
        ))
    }

    fn send(&self, command: ClipboardCommand) -> Result<(), ClipboardError> {
        self.command_tx
            .send(command)
            .map_err(|_| ClipboardError::WorkerStopped)
    }
}

fn take_current(
    pending: &mut Option<ClipboardEvent>,
    check: impl FnOnce(ClipboardObservation) -> Option<bool>,
) -> Option<ClipboardEvent> {
    let event = pending.as_ref()?;
    if let Some(observation) = event.observation
        && !check(observation)?
    {
        *pending = None;
        return None;
    }
    pending.take()
}

fn with_clipboard<T>(operation: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    #[cfg(target_os = "macos")]
    {
        crate::pasteboard::access(|_| operation())
    }
    #[cfg(not(target_os = "macos"))]
    operation()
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
    last_observation: Option<ClipboardObservation>,
    last_seen: Option<[u8; 32]>,
    suppressed: Option<[u8; 32]>,
    last_poll: Instant,
}

impl WorkerState {
    fn record_applied(&mut self, payload: &ClipboardPayload) {
        self.suppressed = Some(payload_hash(payload));
        self.last_observation = None;
        self.last_seen = None;
    }
}

fn run_worker(
    enabled: bool,
    command_rx: Receiver<ClipboardCommand>,
    event_tx: Sender<ClipboardEvent>,
    ready_tx: Sender<Result<(), String>>,
) {
    let mut clipboard = match with_clipboard(|| Clipboard::new().map_err(|e| e.to_string())) {
        Ok(clipboard) => clipboard,
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };
    if ready_tx.send(Ok(())).is_err() {
        return;
    }

    let mut state = WorkerState {
        enabled,
        last_observation: None,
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
                state.last_observation = None;
                state.last_seen = None;
                state.suppressed = None;
                state.last_poll = Instant::now() - POLL_INTERVAL;
            }
            true
        }
        ClipboardCommand::Apply(payload) => {
            if state.enabled {
                let mut written = false;
                match with_clipboard(|| {
                    apply_payload(clipboard, &payload)?;
                    written = true;
                    Ok(read_payload(clipboard))
                }) {
                    Ok(applied) => state.record_applied(applied.as_ref().unwrap_or(&payload)),
                    Err(_) if written => state.record_applied(&payload),
                    Err(error) => log::warn!("failed to apply remote clipboard: {error}"),
                }
            }
            true
        }
        ClipboardCommand::Shutdown => false,
    }
}

fn poll_clipboard(
    clipboard: &mut Clipboard,
    event_tx: &Sender<ClipboardEvent>,
    state: &mut WorkerState,
) {
    if let Some(event) = read_update(state, observe_clipboard, || {
        with_clipboard(|| Ok(read_payload(clipboard)))
            .ok()
            .flatten()
    }) {
        let _ = event_tx.send(event);
    }
}

fn observe_clipboard() -> Result<Option<ClipboardObservation>, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        crate::file_bridge::current_clipboard_observation().map(Some)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok(None)
    }
}

fn read_update(
    state: &mut WorkerState,
    mut observe: impl FnMut() -> Result<Option<ClipboardObservation>, String>,
    read: impl FnOnce() -> Option<ClipboardPayload>,
) -> Option<ClipboardEvent> {
    let before = observe().ok()?;
    if before.is_some() && before == state.last_observation {
        return None;
    }
    if before.is_some_and(|observation| observation.kind == ClipboardContentKind::Files) {
        state.last_observation = before;
        state.last_seen = None;
        state.suppressed = None;
        return None;
    }
    let payload = read()?;
    if observe().ok()? != before {
        return None;
    }
    state.last_observation = before;
    let hash = payload_hash(&payload);
    if before.is_none() && state.last_seen == Some(hash) {
        return None;
    }
    state.last_seen = Some(hash);

    if state.suppressed == Some(hash) {
        state.suppressed = None;
        return None;
    }
    state.suppressed = None;
    Some(ClipboardEvent {
        payload,
        observation: before,
    })
}

fn read_payload(clipboard: &mut Clipboard) -> Option<ClipboardPayload> {
    #[cfg(target_os = "macos")]
    if !crate::pasteboard::can_share(&objc2_app_kit::NSPasteboard::generalPasteboard()) {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_bridge::ClipboardGeneration;

    fn state() -> WorkerState {
        WorkerState {
            enabled: true,
            last_observation: None,
            last_seen: None,
            suppressed: None,
            last_poll: Instant::now(),
        }
    }

    fn observation(generation: u64, kind: ClipboardContentKind) -> ClipboardObservation {
        ClipboardObservation {
            generation: ClipboardGeneration::new(generation),
            kind,
        }
    }

    fn read_text(
        state: &mut WorkerState,
        observation: ClipboardObservation,
        text: &str,
    ) -> Option<ClipboardEvent> {
        read_update(
            state,
            || Ok(Some(observation)),
            || Some(ClipboardPayload::Text(text.to_owned())),
        )
    }

    #[test]
    fn busy_pasteboard_defers_validation_and_drops_stale_data() {
        let current = observation(9, ClipboardContentKind::Regular);
        let mut pending = read_text(&mut state(), current, "example");
        assert!(take_current(&mut pending, |_| None).is_none());
        assert!(pending.is_some());
        assert!(take_current(&mut pending, |value| Some(value == current)).is_some());
        assert!(pending.is_none());
        pending = read_text(&mut state(), current, "stale");
        assert!(take_current(&mut pending, |_| Some(false)).is_none());
        assert!(pending.is_none());
    }

    #[test]
    fn unchanged_generation_does_not_read_payload_again() {
        let mut state = state();
        let generation = observation(1, ClipboardContentKind::Regular);
        assert!(read_text(&mut state, generation, "hello").is_some());
        assert!(
            read_update(
                &mut state,
                || Ok(Some(generation)),
                || panic!("unchanged clipboard payload must not be read"),
            )
            .is_none()
        );
    }

    #[test]
    fn changed_generation_during_read_is_retried_without_consuming_it() {
        let mut state = state();
        let before = observation(1, ClipboardContentKind::Regular);
        let after = observation(2, ClipboardContentKind::Regular);
        let mut observations = [before, after].into_iter();
        assert!(
            read_update(
                &mut state,
                || Ok(observations.next()),
                || Some(ClipboardPayload::Text("stale".to_owned())),
            )
            .is_none()
        );
        assert_eq!(state.last_observation, None);
        let event = read_text(&mut state, after, "current").unwrap();
        assert_eq!(event.observation, Some(after));
        assert_eq!(event.payload, ClipboardPayload::Text("current".to_owned()));
    }

    #[test]
    fn remote_apply_is_suppressed_but_a_later_local_copy_is_shared() {
        let mut state = state();
        state.record_applied(&ClipboardPayload::Text("remote".to_owned()));
        assert!(
            read_text(
                &mut state,
                observation(1, ClipboardContentKind::Regular),
                "remote",
            )
            .is_none()
        );
        assert!(
            read_text(
                &mut state,
                observation(2, ClipboardContentKind::Regular),
                "remote",
            )
            .is_some()
        );
    }

    #[test]
    fn file_clipboard_does_not_read_text_or_keep_remote_text_suppression() {
        let mut state = state();
        state.record_applied(&ClipboardPayload::Text("text".to_owned()));
        let files = observation(2, ClipboardContentKind::Files);
        assert!(
            read_update(
                &mut state,
                || Ok(Some(files)),
                || panic!("file clipboard must not be read as text or an image"),
            )
            .is_none()
        );
        assert!(
            read_text(
                &mut state,
                observation(3, ClipboardContentKind::Regular),
                "text",
            )
            .is_some()
        );
    }

    #[test]
    fn failed_observation_keeps_generation_available_for_retry() {
        let mut state = state();
        assert!(
            read_update(
                &mut state,
                || Err("clipboard is changing".to_owned()),
                || panic!("a failed observation must not start a payload read"),
            )
            .is_none()
        );
        assert!(
            read_text(
                &mut state,
                observation(1, ClipboardContentKind::Regular),
                "current",
            )
            .is_some()
        );
    }
}
