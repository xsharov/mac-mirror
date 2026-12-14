#![cfg(target_os = "macos")]
#![allow(unsafe_code)]

mod format;
mod native;
mod setup;

pub(super) fn validate_output(device: u32) -> Result<(), String> {
    let description = setup::get_asbd(
        device,
        objc2_core_audio::kAudioDevicePropertyStreamFormat,
        objc2_core_audio::kAudioObjectPropertyScopeOutput,
    ).map_err(|error| format!("Cannot read the BlackHole 2ch output format ({error}). Restart the Mac and check again."))?;
    if (description.mSampleRate - f64::from(SAMPLE_RATE)).abs() > 0.5 {
        return Err(format!(
            "BlackHole 2ch is at {:.0} Hz. In Audio MIDI Setup, select BlackHole 2ch and change Format to 48,000 Hz.",
            description.mSampleRate
        ));
    }
    match format::StreamFormat::validate(description).map(|format| format.layout) {
        Ok(format::BufferLayout::Interleaved) => Ok(()),
        _ => Err("Unsupported BlackHole format. In Audio MIDI Setup, select BlackHole 2ch and use 48,000 Hz, 2-channel, 32-bit float.".into()),
    }
}

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use native::NativeCapture;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const FRAMES_PER_BLOCK: usize = 240;

const BLOCK_QUEUE_CAPACITY: usize = 16;
const IDLE_POLL: Duration = Duration::from_millis(1);
const WORKER_FAILED_STATUS: i32 = -10_100;
const WORKER_PANICKED_STATUS: i32 = -10_101;

pub type StereoFrame = [f32; CHANNELS];
pub type AudioBlock = [StereoFrame; FRAMES_PER_BLOCK];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureError {
    pub operation: &'static str,
    pub status: i32,
}

impl CaptureError {
    pub(crate) const fn new(operation: &'static str, status: i32) -> Self {
        Self { operation, status }
    }

    pub fn is_permission_denied(&self) -> bool {
        self.status == objc2_core_audio::kAudioDevicePermissionsError
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Core Audio operation {} failed with status {}",
            self.operation, self.status
        )
    }
}

impl std::error::Error for CaptureError {}

pub struct CaptureStream {
    pub(super) isolated: bool,
    receiver: Receiver<AudioBlock>,
    stop_requested: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<(), CaptureError>>>,
}

impl CaptureStream {
    pub fn start() -> Result<Self, CaptureError> {
        let (block_sender, receiver) = mpsc::sync_channel(BLOCK_QUEUE_CAPACITY);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let stop_requested = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop_requested);
        let worker = thread::Builder::new()
            .name("audio-mirror-capture".into())
            .spawn(move || capture_worker(block_sender, ready_sender, worker_stop))
            .map_err(|error| {
                CaptureError::new(
                    "spawn_capture_worker",
                    error.raw_os_error().unwrap_or(WORKER_FAILED_STATUS),
                )
            })?;

        match ready_receiver.recv() {
            Ok(Ok(isolated)) => Ok(Self {
                isolated,
                receiver,
                stop_requested,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(_) => match worker.join() {
                Ok(Err(error)) => Err(error),
                Ok(Ok(())) => Err(CaptureError::new(
                    "capture_worker_stopped",
                    WORKER_FAILED_STATUS,
                )),
                Err(_) => Err(CaptureError::new(
                    "capture_worker_panicked",
                    WORKER_PANICKED_STATUS,
                )),
            },
        }
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<AudioBlock, RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    pub fn stop(&mut self) -> Result<(), CaptureError> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        self.stop_requested.store(true, Ordering::Release);
        worker.thread().unpark();
        let result = match worker.join() {
            Ok(result) => result,
            Err(_) => Err(CaptureError::new(
                "capture_worker_panicked",
                WORKER_PANICKED_STATUS,
            )),
        };
        while self.receiver.try_recv().is_ok() {}
        result
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn capture_worker(
    sender: SyncSender<AudioBlock>,
    ready: SyncSender<Result<bool, CaptureError>>,
    stop_requested: Arc<AtomicBool>,
) -> Result<(), CaptureError> {
    let mut capture = match NativeCapture::start() {
        Ok(capture) => capture,
        Err(error) => {
            let _ = ready.send(Err(error));
            return Err(error);
        }
    };
    if ready.send(Ok(capture.isolated)).is_err() {
        return capture.stop();
    }

    let mut blocks = BlockWriter::new(sender);
    while !stop_requested.load(Ordering::Acquire) && blocks.connected {
        let drained = capture.drain_into(|frame| blocks.push(frame));
        if drained == 0 {
            thread::park_timeout(IDLE_POLL);
        }
    }
    capture.stop()
}

struct BlockWriter {
    sender: SyncSender<AudioBlock>,
    block: AudioBlock,
    frames: usize,
    connected: bool,
}

impl BlockWriter {
    fn new(sender: SyncSender<AudioBlock>) -> Self {
        Self {
            sender,
            block: [[0.0; CHANNELS]; FRAMES_PER_BLOCK],
            frames: 0,
            connected: true,
        }
    }

    fn push(&mut self, frame: StereoFrame) {
        self.block[self.frames] = frame;
        self.frames += 1;
        if self.frames != FRAMES_PER_BLOCK {
            return;
        }
        self.frames = 0;
        let block = std::mem::replace(&mut self.block, [[0.0; CHANNELS]; FRAMES_PER_BLOCK]);
        match self.sender.try_send(block) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => self.connected = false,
        }
    }
}
