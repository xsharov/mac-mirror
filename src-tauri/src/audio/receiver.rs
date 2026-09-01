use super::allowlist::PeerAllowlist;
use super::output::{AudioOutput, OutputVolume};
use audio_mirror_wire::{MediaCommand, PACKET_BYTES, decode_packet, encode_media_command};
use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub struct ReceiverService {
    inner: Mutex<ServiceState>,
    runtime: Arc<Mutex<RuntimeState>>,
    allowlist: Arc<PeerAllowlist>,
    settings_path: PathBuf,
    volume: OutputVolume,
}

struct ServiceState {
    worker: Option<ReceiverWorker>,
    last_port: u16,
    last_buffer_milliseconds: u16,
}

struct ReceiverWorker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    audio: AudioOutput,
    control_socket: UdpSocket,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ReceiverStatus {
    Stopped,
    Listening,
    Receiving,
    Error,
}

struct RuntimeState {
    status: ReceiverStatus,
    port: Option<u16>,
    buffer_milliseconds: Option<u16>,
    active_peer: Option<Ipv4Addr>,
    active_endpoint: Option<SocketAddrV4>,
    received_packets: u64,
    invalid_packets: u64,
    ignored_packets: u64,
    last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverSnapshot {
    status: ReceiverStatus,
    port: Option<u16>,
    buffer_milliseconds: Option<u16>,
    pending_peer: Option<String>,
    active_peer: Option<String>,
    allowed_peers: Vec<String>,
    received_packets: u64,
    invalid_packets: u64,
    ignored_packets: u64,
    lost_packets: u64,
    underrun_packets: u64,
    late_packets: u64,
    duplicate_packets: u64,
    dropped_packets: u64,
    buffered_milliseconds: usize,
    stream_resets: u64,
    volume_percent: u32,
    media_controls_available: bool,
    last_error: Option<String>,
}

impl ReceiverService {
    pub fn new(allowlist_path: PathBuf, settings_path: PathBuf) -> Self {
        let (last_port, last_buffer_milliseconds, volume_percent) = load_settings(&settings_path);
        Self {
            inner: Mutex::new(ServiceState {
                worker: None,
                last_port,
                last_buffer_milliseconds,
            }),
            runtime: Arc::new(Mutex::new(RuntimeState::stopped())),
            allowlist: Arc::new(PeerAllowlist::load(allowlist_path)),
            settings_path,
            volume: OutputVolume::new(volume_percent),
        }
    }

    pub fn start(&self, port: u16, buffer_milliseconds: u16) -> Result<(), String> {
        if port == 0 {
            return Err("UDP port must be between 1 and 65535".to_owned());
        }
        if !(20..=500).contains(&buffer_milliseconds) {
            return Err("buffer must be between 20 and 500 milliseconds".to_owned());
        }
        save_settings(
            &self.settings_path,
            port,
            buffer_milliseconds,
            self.volume.percent(),
        )?;
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        inner.last_port = port;
        inner.last_buffer_milliseconds = buffer_milliseconds;
        if inner.has_running_worker() {
            return Err("receiver is already running".to_owned());
        }
        if let Some(mut previous) = inner.worker.take() {
            previous.stop.store(true, Ordering::Release);
            if let Some(thread) = previous.thread.take() {
                let _ = thread.join();
            }
            let _ = previous.audio.stop();
        }
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
            .map_err(|error| format!("could not bind UDP port {port}: {error}"))?;
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .map_err(|error| format!("could not configure UDP receiver: {error}"))?;
        let control_socket = socket
            .try_clone()
            .map_err(|error| format!("could not prepare UDP media controls: {error}"))?;
        let audio = AudioOutput::start(buffer_milliseconds, self.volume.clone())
            .map_err(|error| error.to_string())?;
        self.allowlist.begin_session();
        {
            let mut runtime = self
                .runtime
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            *runtime = RuntimeState {
                status: ReceiverStatus::Listening,
                port: Some(port),
                buffer_milliseconds: Some(buffer_milliseconds),
                active_peer: None,
                active_endpoint: None,
                received_packets: 0,
                invalid_packets: 0,
                ignored_packets: 0,
                last_error: None,
            };
        }
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let runtime = Arc::clone(&self.runtime);
        let allowlist = Arc::clone(&self.allowlist);
        let worker_audio = audio.clone();
        let thread = thread::Builder::new()
            .name("audio-mirror-udp-receiver".to_owned())
            .spawn(move || receive_loop(socket, worker_audio, worker_stop, runtime, allowlist))
            .map_err(|error| format!("could not start UDP receiver: {error}"))?;
        inner.worker = Some(ReceiverWorker {
            stop,
            thread: Some(thread),
            audio,
            control_socket,
        });
        Ok(())
    }

    pub fn start_last(&self) -> Result<(), String> {
        let (port, buffer_milliseconds) = {
            let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            (inner.last_port, inner.last_buffer_milliseconds)
        };
        self.start(port, buffer_milliseconds)
    }

    pub fn set_start_error(&self, error: String) {
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        runtime.status = ReceiverStatus::Error;
        runtime.last_error = Some(error);
    }

    pub fn set_volume(&self, volume_percent: u32) -> Result<(), String> {
        if volume_percent > 100 {
            return Err("volume must be between 0 and 100 percent".to_owned());
        }
        let (port, buffer_milliseconds) = {
            let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            (inner.last_port, inner.last_buffer_milliseconds)
        };
        save_settings(
            &self.settings_path,
            port,
            buffer_milliseconds,
            volume_percent,
        )?;
        self.volume.set_percent(volume_percent);
        Ok(())
    }

    pub fn send_media_command(&self, command: MediaCommand) -> Result<(), String> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let worker = inner
            .worker
            .as_ref()
            .filter(|worker| {
                worker
                    .thread
                    .as_ref()
                    .is_some_and(|thread| !thread.is_finished())
            })
            .ok_or_else(|| "receiver is not running".to_owned())?;
        let endpoint = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active_endpoint
            .ok_or_else(|| "no active sender is connected".to_owned())?;
        let packet = encode_media_command(command);
        let written = worker
            .control_socket
            .send_to(&packet, endpoint)
            .map_err(|error| format!("could not send media command: {error}"))?;
        if written != packet.len() {
            return Err(format!(
                "UDP media command wrote {written} of {} bytes",
                packet.len()
            ));
        }
        Ok(())
    }

    pub fn toggle(&self) -> Result<bool, String> {
        if self.is_running() {
            self.stop()?;
            return Ok(false);
        }
        let (port, buffer_milliseconds) = {
            let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            (inner.last_port, inner.last_buffer_milliseconds)
        };
        self.start(port, buffer_milliseconds)?;
        Ok(true)
    }

    pub fn is_running(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .has_running_worker()
    }

    pub fn stop(&self) -> Result<(), String> {
        let worker = {
            let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
            inner.worker.take()
        };
        if let Some(mut worker) = worker {
            worker.stop.store(true, Ordering::Release);
            if worker
                .thread
                .take()
                .is_some_and(|thread| thread.join().is_err())
            {
                return Err("UDP receiver thread stopped unexpectedly".to_owned());
            }
            worker.audio.stop().map_err(|error| error.to_string())?;
        }
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        runtime.status = ReceiverStatus::Stopped;
        runtime.port = None;
        runtime.buffer_milliseconds = None;
        runtime.active_peer = None;
        runtime.active_endpoint = None;
        Ok(())
    }

    pub fn approve(&self, value: &str) -> Result<(), String> {
        self.allowlist.approve(parse_ip(value)?)
    }

    pub fn deny(&self, value: &str) -> Result<(), String> {
        self.allowlist.deny(parse_ip(value)?);
        Ok(())
    }

    pub fn forget(&self, value: &str) -> Result<(), String> {
        self.allowlist.forget(parse_ip(value)?)
    }

    pub fn snapshot(&self) -> ReceiverSnapshot {
        let audio = self
            .inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .worker
            .as_ref()
            .map(|worker| worker.audio.snapshot())
            .unwrap_or_default();
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (pending, allowed) = self.allowlist.snapshot();
        let audio_stopped = runtime.status != ReceiverStatus::Stopped && !audio.running;
        ReceiverSnapshot {
            status: if audio_stopped {
                ReceiverStatus::Error
            } else {
                runtime.status
            },
            port: runtime.port,
            buffer_milliseconds: runtime.buffer_milliseconds,
            pending_peer: pending.map(|ip| ip.to_string()),
            active_peer: runtime.active_peer.map(|ip| ip.to_string()),
            allowed_peers: allowed.into_iter().map(|ip| ip.to_string()).collect(),
            received_packets: runtime.received_packets,
            invalid_packets: runtime.invalid_packets,
            ignored_packets: runtime.ignored_packets,
            lost_packets: audio.lost_packets,
            underrun_packets: audio.underrun_packets,
            late_packets: audio.late_packets,
            duplicate_packets: audio.duplicate_packets,
            dropped_packets: audio.dropped_packets,
            buffered_milliseconds: audio.buffered_packets.saturating_mul(5),
            stream_resets: audio.stream_resets,
            volume_percent: self.volume.percent(),
            media_controls_available: runtime.active_endpoint.is_some(),
            last_error: runtime.last_error.clone().or_else(|| {
                audio_stopped.then(|| "Windows audio output stopped unexpectedly".to_owned())
            }),
        }
    }
}

impl ServiceState {
    fn has_running_worker(&self) -> bool {
        self.worker.as_ref().is_some_and(|worker| {
            worker
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
        })
    }
}

impl Drop for ReceiverService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl RuntimeState {
    fn stopped() -> Self {
        Self {
            status: ReceiverStatus::Stopped,
            port: None,
            buffer_milliseconds: None,
            active_peer: None,
            active_endpoint: None,
            received_packets: 0,
            invalid_packets: 0,
            ignored_packets: 0,
            last_error: None,
        }
    }
}

fn receive_loop(
    socket: UdpSocket,
    audio: AudioOutput,
    stop: Arc<AtomicBool>,
    runtime: Arc<Mutex<RuntimeState>>,
    allowlist: Arc<PeerAllowlist>,
) {
    let mut buffer = [0_u8; PACKET_BYTES + 1];
    let mut active: Option<(SocketAddrV4, Instant)> = None;
    while !stop.load(Ordering::Acquire) {
        match socket.recv_from(&mut buffer) {
            Ok((length, source)) => {
                let Ok(packet) = decode_packet(&buffer[..length]) else {
                    with_runtime(&runtime, |state| {
                        state.invalid_packets = state.invalid_packets.saturating_add(1)
                    });
                    continue;
                };
                let SocketAddr::V4(endpoint) = source else {
                    continue;
                };
                let ip = *endpoint.ip();
                if !allowlist.accepts_or_requests(ip) {
                    with_runtime(&runtime, |state| {
                        state.ignored_packets = state.ignored_packets.saturating_add(1)
                    });
                    continue;
                }
                let now = Instant::now();
                if active.is_some_and(|(current, seen)| {
                    current != endpoint && now.duration_since(seen) < Duration::from_secs(1)
                }) {
                    with_runtime(&runtime, |state| {
                        state.ignored_packets = state.ignored_packets.saturating_add(1)
                    });
                    continue;
                }
                active = Some((endpoint, now));
                let _ = audio.push(packet.header.ssrc, packet.header.sequence, packet.frames);
                with_runtime(&runtime, |state| {
                    state.status = ReceiverStatus::Receiving;
                    state.active_peer = Some(ip);
                    state.active_endpoint = Some(endpoint);
                    state.received_packets = state.received_packets.saturating_add(1);
                    state.last_error = None;
                });
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::TimedOut
                        | ErrorKind::Interrupted
                        | ErrorKind::ConnectionReset
                ) =>
            {
                if active.is_some_and(|(_, seen)| seen.elapsed() >= Duration::from_secs(1)) {
                    active = None;
                    with_runtime(&runtime, |state| {
                        state.status = ReceiverStatus::Listening;
                        state.active_peer = None;
                    });
                }
            }
            Err(error) => {
                with_runtime(&runtime, |state| {
                    state.status = ReceiverStatus::Error;
                    state.last_error = Some(format!("UDP receive failed: {error}"));
                });
                break;
            }
        }
    }
}

fn with_runtime(runtime: &Mutex<RuntimeState>, update: impl FnOnce(&mut RuntimeState)) {
    let mut state = runtime.lock().unwrap_or_else(|error| error.into_inner());
    update(&mut state);
}

fn parse_ip(value: &str) -> Result<Ipv4Addr, String> {
    value
        .parse()
        .map_err(|_| format!("invalid IPv4 address: {value}"))
}

fn load_settings(path: &Path) -> (u16, u16, u32) {
    let Some(contents) = fs::read_to_string(path).ok() else {
        return (49_151, 120, 100);
    };
    let mut values = contents.lines();
    let port = values
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(49_151);
    let buffer_milliseconds = values
        .next()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|value| (20..=500).contains(value))
        .unwrap_or(120);
    let volume_percent = values
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| *value <= 100)
        .unwrap_or(100);
    (port, buffer_milliseconds, volume_percent)
}

fn save_settings(
    path: &Path,
    port: u16,
    buffer_milliseconds: u16,
    volume_percent: u32,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create receiver settings directory: {error}"))?;
    }
    fs::write(
        path,
        format!("{port}\n{buffer_milliseconds}\n{volume_percent}\n"),
    )
    .map_err(|error| format!("could not save receiver settings: {error}"))
}
