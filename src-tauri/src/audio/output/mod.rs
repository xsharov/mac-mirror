mod jitter;
mod wasapi;

use std::error::Error;
use std::fmt::{Display, Formatter};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
pub const FRAMES_PER_BLOCK: usize = 240;
pub type StereoBlock = [[i16; 2]; FRAMES_PER_BLOCK];

const PACKET_QUEUE_CAPACITY: usize = 256;
const PACKET_MILLISECONDS: usize = 5;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioError {
    Native { stage: &'static str, code: i32 },
    InvalidDevicePeriod,
    InvalidBufferSize,
    ThreadSpawn,
    WorkerExited,
    WorkerPanicked,
    StatePoisoned,
}

impl Display for AudioError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Native { stage, code } => {
                write!(formatter, "{stage} failed with HRESULT 0x{code:08x}")
            }
            Self::InvalidDevicePeriod => {
                formatter.write_str("WASAPI returned an invalid device period")
            }
            Self::InvalidBufferSize => {
                formatter.write_str("WASAPI returned an invalid buffer size")
            }
            Self::ThreadSpawn => formatter.write_str("failed to spawn the WASAPI worker"),
            Self::WorkerExited => formatter.write_str("WASAPI worker exited before startup"),
            Self::WorkerPanicked => formatter.write_str("WASAPI worker panicked"),
            Self::StatePoisoned => formatter.write_str("audio worker state is poisoned"),
        }
    }
}

impl Error for AudioError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PushError {
    QueueFull,
    Stopped,
}

impl Display for PushError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::QueueFull => "audio packet queue is full",
            Self::Stopped => "audio output is stopped",
        })
    }
}

impl Error for PushError {}

#[derive(Clone)]
pub struct StreamGain {
    percent: Arc<AtomicU32>,
}

impl StreamGain {
    pub fn new(percent: u32) -> Self {
        Self {
            percent: Arc::new(AtomicU32::new(percent)),
        }
    }

    pub fn percent(&self) -> u32 {
        self.percent.load(Ordering::Relaxed)
    }

    pub fn set_percent(&self, percent: u32) {
        self.percent.store(percent, Ordering::Relaxed);
    }

    fn apply(&self, frames: &mut [[f32; 2]]) {
        let percent = self.percent();
        if percent == 100 {
            return;
        }
        let gain = percent as f32 / 100.0;
        for sample in frames.as_flattened_mut() {
            *sample *= gain;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AudioSnapshot {
    pub running: bool,
    pub active_ssrc: Option<u32>,
    pub buffered_packets: usize,
    pub accepted_packets: u64,
    pub lost_packets: u64,
    pub underrun_packets: u64,
    pub late_packets: u64,
    pub duplicate_packets: u64,
    pub reordered_packets: u64,
    pub dropped_packets: u64,
    pub stream_resets: u64,
}

pub(crate) struct Packet {
    pub(crate) ssrc: u32,
    pub(crate) sequence: u16,
    pub(crate) frames: StereoBlock,
}

pub(crate) struct Stats {
    active: AtomicBool,
    active_ssrc: AtomicU32,
    buffered_packets: AtomicUsize,
    accepted_packets: AtomicU64,
    lost_packets: AtomicU64,
    underrun_packets: AtomicU64,
    late_packets: AtomicU64,
    duplicate_packets: AtomicU64,
    reordered_packets: AtomicU64,
    dropped_packets: AtomicU64,
    stream_resets: AtomicU64,
}

impl Stats {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            active_ssrc: AtomicU32::new(0),
            buffered_packets: AtomicUsize::new(0),
            accepted_packets: AtomicU64::new(0),
            lost_packets: AtomicU64::new(0),
            underrun_packets: AtomicU64::new(0),
            late_packets: AtomicU64::new(0),
            duplicate_packets: AtomicU64::new(0),
            reordered_packets: AtomicU64::new(0),
            dropped_packets: AtomicU64::new(0),
            stream_resets: AtomicU64::new(0),
        }
    }

    fn snapshot(&self, running: bool) -> AudioSnapshot {
        AudioSnapshot {
            running,
            active_ssrc: self
                .active
                .load(Ordering::Acquire)
                .then(|| self.active_ssrc.load(Ordering::Relaxed)),
            buffered_packets: self.buffered_packets.load(Ordering::Relaxed),
            accepted_packets: self.accepted_packets.load(Ordering::Relaxed),
            lost_packets: self.lost_packets.load(Ordering::Relaxed),
            underrun_packets: self.underrun_packets.load(Ordering::Relaxed),
            late_packets: self.late_packets.load(Ordering::Relaxed),
            duplicate_packets: self.duplicate_packets.load(Ordering::Relaxed),
            reordered_packets: self.reordered_packets.load(Ordering::Relaxed),
            dropped_packets: self.dropped_packets.load(Ordering::Relaxed),
            stream_resets: self.stream_resets.load(Ordering::Relaxed),
        }
    }
}

struct Inner {
    packets: SyncSender<Packet>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<Result<(), AudioError>>>>,
}

impl Inner {
    fn stop(&self) -> Result<(), AudioError> {
        self.stop.store(true, Ordering::Release);
        let worker = self
            .worker
            .lock()
            .map_err(|_| AudioError::StatePoisoned)?
            .take();
        let Some(worker) = worker else {
            return Ok(());
        };
        worker.join().map_err(|_| AudioError::WorkerPanicked)?
    }

    fn running(&self) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return false;
        }
        self.worker
            .lock()
            .ok()
            .and_then(|worker| worker.as_ref().map(|worker| !worker.is_finished()))
            .unwrap_or(false)
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Clone)]
pub struct AudioOutput {
    inner: Arc<Inner>,
}

impl AudioOutput {
    pub fn start(buffer_milliseconds: u16, gain: StreamGain) -> Result<Self, AudioError> {
        let (packet_tx, packet_rx) = sync_channel(PACKET_QUEUE_CAPACITY);
        let (ready_tx, ready_rx) = sync_channel(1);
        let stats = Arc::new(Stats::new());
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stats = Arc::clone(&stats);
        let worker_stop = Arc::clone(&stop);
        let target_packets = usize::from(buffer_milliseconds).div_ceil(PACKET_MILLISECONDS);
        let worker = thread::Builder::new()
            .name("audio-mirror-wasapi".to_owned())
            .spawn(move || {
                wasapi::run(
                    packet_rx,
                    worker_stats,
                    worker_stop,
                    ready_tx,
                    target_packets,
                    gain,
                )
            })
            .map_err(|_| AudioError::ThreadSpawn)?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                inner: Arc::new(Inner {
                    packets: packet_tx,
                    stats,
                    stop,
                    worker: Mutex::new(Some(worker)),
                }),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(_) => match worker.join() {
                Ok(Err(error)) => Err(error),
                Ok(Ok(())) => Err(AudioError::WorkerExited),
                Err(_) => Err(AudioError::WorkerPanicked),
            },
        }
    }

    pub fn push(&self, ssrc: u32, sequence: u16, frames: StereoBlock) -> Result<(), PushError> {
        if self.inner.stop.load(Ordering::Acquire) {
            return Err(PushError::Stopped);
        }
        match self.inner.packets.try_send(Packet {
            ssrc,
            sequence,
            frames,
        }) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.inner
                    .stats
                    .dropped_packets
                    .fetch_add(1, Ordering::Relaxed);
                Err(PushError::QueueFull)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.inner.stop.store(true, Ordering::Release);
                Err(PushError::Stopped)
            }
        }
    }

    pub fn snapshot(&self) -> AudioSnapshot {
        self.inner.stats.snapshot(self.inner.running())
    }

    pub fn stop(&self) -> Result<(), AudioError> {
        self.inner.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receiver_gain_scales_both_channels_of_each_new_block() {
        let control = StreamGain::new(100);
        let playback = control.clone();
        let input = [[-1.0, 0.5], [0.25, -0.75]];
        let render = || {
            let mut frames = input;
            playback.apply(&mut frames);
            frames
        };
        assert_eq!(render(), input);
        control.set_percent(50);
        assert_eq!(render(), [[-0.5, 0.25], [0.125, -0.375]]);
        control.set_percent(0);
        assert_eq!(render(), [[0.0; 2]; 2]);
        control.set_percent(100);
        assert_eq!(render(), input);
    }
}
