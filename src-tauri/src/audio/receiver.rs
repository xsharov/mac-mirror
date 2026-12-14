use super::allowlist::PeerAllowlist;
use super::output::{AudioOutput, OutputVolume};
use audio_mirror_wire::microphone::{self, Request};
use audio_mirror_wire::{MediaCommand, decode_packet, encode_media_command};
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
    microphone: Option<JoinHandle<()>>,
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
    active: Option<(SocketAddrV4, Instant)>,
    stream: u32,
    request: Option<MicRequest>,
    microphone_error: Option<String>,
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
    microphone_session: Option<String>,
    microphone_enabled: bool,
    microphone_error: Option<String>,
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
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.has_running_worker() {
            return Err("receiver is already running".to_owned());
        }
        if let Some(previous) = inner.worker.take() {
            let _ = previous.shutdown();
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
                active: None,
                stream: 0,
                request: None,
                microphone_error: None,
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
            .map_err(|error| {
                let message = format!("could not start UDP receiver: {error}");
                self.set_start_error(message.clone());
                message
            })?;
        let worker = ReceiverWorker {
            stop,
            thread: Some(thread),
            audio,
            control_socket,
            microphone: None,
        };
        if let Err(error) = save_settings(
            &self.settings_path,
            port,
            buffer_milliseconds,
            self.volume.percent(),
        ) {
            let _ = worker.shutdown();
            self.set_start_error(error.clone());
            return Err(error);
        }
        inner.last_port = port;
        inner.last_buffer_milliseconds = buffer_milliseconds;
        inner.worker = Some(worker);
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
        *runtime = RuntimeState::stopped();
        runtime.status = ReceiverStatus::Error;
        runtime.last_error = Some(error);
    }

    pub fn set_volume(&self, volume_percent: u32) -> Result<(), String> {
        if volume_percent > 100 {
            return Err("volume must be between 0 and 100 percent".to_owned());
        }
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        save_settings(
            &self.settings_path,
            inner.last_port,
            inner.last_buffer_milliseconds,
            volume_percent,
        )?;
        self.volume.set_percent(volume_percent);
        Ok(())
    }

    pub fn set_microphone(&self, enabled: bool, session: Option<String>) -> Result<(), String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let worker = inner
            .worker
            .as_mut()
            .ok_or("Start the audio receiver first.")?;
        if !enabled {
            if let Some(request) = self
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .request
                .as_mut()
            {
                request.shared = false;
            }
            if let Some(thread) = worker.microphone.take() {
                let _ = thread.join();
            }
            return Ok(());
        }
        if !worker.running() {
            return Err("The receiver has stopped.".into());
        }
        let socket = worker
            .control_socket
            .try_clone()
            .map_err(|e| e.to_string())?;
        let runtime = self.runtime.clone();
        let stop = worker.stop.clone();
        let audio = worker.audio.clone();
        let mut state = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let endpoint = state.current_endpoint(now).ok_or("No active stream.")?;
        let request = state
            .request
            .as_mut()
            .filter(|r| Some(&r.id) == session.as_ref())
            .ok_or("The microphone request expired. Check the current Mac.")?;
        if request.shared {
            return Ok(());
        }
        let id = request.id.clone();
        let handle = thread::Builder::new()
            .name("windows-microphone".into())
            .spawn(move || {
                let result = super::microphone::capture(|block| {
                    let mut state = runtime.lock().unwrap_or_else(|e| e.into_inner());
                    if stop.load(Ordering::Acquire)
                        || !audio.snapshot().running
                        || state.current_endpoint(Instant::now()) != Some(endpoint)
                    {
                        return Ok(false);
                    }
                    let Some(request) = state.request.as_mut().filter(|r| r.id == id && r.shared)
                    else {
                        return Ok(false);
                    };
                    if let Some(block) = block {
                        request.send(&socket, endpoint, block)?;
                    }
                    Ok(true)
                });
                let mut state = runtime.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(r) = state.request.as_mut().filter(|r| r.id == id) {
                    r.shared = false;
                    state.microphone_error = result.err();
                }
            })
            .map_err(|e| e.to_string())?;
        request.shared = true;
        state.microphone_error = None;
        worker.microphone = Some(handle);
        Ok(())
    }

    pub fn send_media_command(&self, command: MediaCommand) -> Result<(), String> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let worker = inner
            .worker
            .as_ref()
            .filter(|worker| worker.running())
            .ok_or_else(|| "receiver is not running".to_owned())?;
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let endpoint = runtime
            .current_endpoint(Instant::now())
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
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let result = inner.worker.take().map_or(Ok(()), ReceiverWorker::shutdown);
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *runtime = RuntimeState::stopped();
        self.allowlist.begin_session();
        result
    }

    pub fn approve(&self, value: &str) -> Result<(), String> {
        self.allowlist.approve(parse_ip(value)?)
    }

    pub fn deny(&self, value: &str) -> Result<(), String> {
        self.allowlist.deny(parse_ip(value)?);
        Ok(())
    }

    pub fn forget(&self, value: &str) -> Result<(), String> {
        let ip = parse_ip(value)?;
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.allowlist.forget(ip)?;
        if runtime
            .active
            .is_some_and(|(endpoint, _)| *endpoint.ip() == ip)
        {
            runtime.clear_sender();
        }
        Ok(())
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
        let mut runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (pending, allowed) = self.allowlist.snapshot();
        let audio_stopped = runtime.status != ReceiverStatus::Stopped && !audio.running;
        let endpoint = runtime
            .current_endpoint(Instant::now())
            .filter(|_| !audio_stopped);
        ReceiverSnapshot {
            status: if audio_stopped {
                ReceiverStatus::Error
            } else {
                runtime.status
            },
            port: runtime.port,
            buffer_milliseconds: runtime.buffer_milliseconds,
            pending_peer: pending.map(|ip| ip.to_string()),
            active_peer: endpoint.map(|source| source.ip().to_string()),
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
            media_controls_available: endpoint.is_some(),
            microphone_session: runtime
                .request
                .as_ref()
                .filter(|_| endpoint.is_some())
                .map(|r| r.id.clone()),
            microphone_enabled: runtime.request.as_ref().is_some_and(|r| r.shared),
            microphone_error: runtime.microphone_error.clone(),
            last_error: runtime.last_error.clone().or_else(|| {
                audio_stopped.then(|| "Windows audio output stopped unexpectedly".to_owned())
            }),
        }
    }
}

impl ServiceState {
    fn has_running_worker(&self) -> bool {
        self.worker.as_ref().is_some_and(ReceiverWorker::running)
    }
}

impl ReceiverWorker {
    fn running(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| !thread.is_finished())
            && self.audio.snapshot().running
    }

    fn shutdown(mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.microphone.take() {
            let _ = thread.join();
        }
        let failed = self
            .thread
            .take()
            .is_some_and(|thread| thread.join().is_err());
        self.audio.stop().map_err(|error| error.to_string())?;
        if failed {
            return Err("UDP receiver thread stopped unexpectedly".to_owned());
        }
        Ok(())
    }
}

impl Drop for ReceiverService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

struct MicRequest {
    id: String,
    token: u32,
    last_seen: Instant,
    shared: bool,
    sequence: u16,
}

impl MicRequest {
    fn send(
        &mut self,
        socket: &UdpSocket,
        endpoint: SocketAddrV4,
        block: &microphone::Samples,
    ) -> Result<(), String> {
        let packet = microphone::encode(self.token, self.sequence, block);
        socket
            .send_to(&packet, endpoint)
            .map_err(|e| format!("Microphone send failed: {e}"))?;
        self.sequence = self.sequence.wrapping_add(1);
        Ok(())
    }
}

impl RuntimeState {
    fn update_request(&mut self, source: SocketAddrV4, request: Request, now: Instant) {
        if self.current_endpoint(now) != Some(source) || self.stream != request.stream {
            return;
        }
        if let Some(current) = &mut self.request
            && current.token == request.token
        {
            if request.enabled {
                current.last_seen = now;
            } else {
                self.request = None;
                self.microphone_error = None;
            }
        } else if request.enabled {
            self.microphone_error = None;
            self.request = Some(MicRequest {
                id: uuid::Uuid::new_v4().to_string(),
                token: request.token,
                last_seen: now,
                shared: false,
                sequence: 0,
            });
        }
    }

    fn clear_sender(&mut self) {
        self.request = None;
        self.microphone_error = None;
        self.active = None;
        if self.status == ReceiverStatus::Receiving {
            self.status = ReceiverStatus::Listening;
        }
    }

    fn current_endpoint(&mut self, now: Instant) -> Option<SocketAddrV4> {
        if self
            .request
            .as_ref()
            .is_some_and(|r| now.saturating_duration_since(r.last_seen) >= Duration::from_secs(1))
        {
            self.request = None;
            self.microphone_error = None;
        }
        let (endpoint, last_seen) = self.active?;
        if self.status != ReceiverStatus::Receiving
            || now.saturating_duration_since(last_seen) >= Duration::from_secs(1)
        {
            self.clear_sender();
            return None;
        }
        Some(endpoint)
    }

    fn stopped() -> Self {
        Self {
            status: ReceiverStatus::Stopped,
            port: None,
            buffer_milliseconds: None,
            active: None,
            stream: 0,
            request: None,
            microphone_error: None,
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
    let mut buffer = vec![0_u8; u16::MAX as usize];
    while !stop.load(Ordering::Acquire) {
        match socket.recv_from(&mut buffer) {
            Ok((length, source)) => {
                if let SocketAddr::V4(endpoint) = source
                    && let Some(request) = Request::decode(&buffer[..length])
                {
                    with_runtime(&runtime, |state| {
                        state.update_request(endpoint, request, Instant::now())
                    });
                    continue;
                }
                let Ok(packet) = decode_packet(&buffer[..length]) else {
                    with_runtime(&runtime, |state| {
                        state.invalid_packets = state.invalid_packets.saturating_add(1)
                    });
                    continue;
                };
                let SocketAddr::V4(endpoint) = source else {
                    continue;
                };
                let mut state = runtime.lock().unwrap_or_else(|error| error.into_inner());
                let now = Instant::now();
                if !allowlist.accepts_or_requests(*endpoint.ip())
                    || state
                        .current_endpoint(now)
                        .is_some_and(|current| current != endpoint)
                {
                    state.ignored_packets = state.ignored_packets.saturating_add(1);
                    continue;
                }
                let _ = audio.push(packet.header.ssrc, packet.header.sequence, packet.frames);
                if state.stream != packet.header.ssrc {
                    state.clear_sender();
                    state.stream = packet.header.ssrc;
                }
                state.status = ReceiverStatus::Receiving;
                state.active = Some((endpoint, now));
                state.received_packets = state.received_packets.saturating_add(1);
                state.last_error = None;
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
                with_runtime(&runtime, |state| {
                    state.current_endpoint(Instant::now());
                });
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
    crate::config::write_atomic(
        path,
        format!("{port}\n{buffer_milliseconds}\n{volume_percent}\n").as_bytes(),
    )
    .map_err(|error| format!("could not save receiver settings: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_the_same_request_preserves_the_voice_sequence() {
        let receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let SocketAddr::V4(endpoint) = receiver.local_addr().unwrap() else {
            unreachable!()
        };
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let now = Instant::now();
        let mut state = RuntimeState::stopped();
        state.status = ReceiverStatus::Receiving;
        state.active = Some((endpoint, now));
        state.stream = 11;
        let request = Request {
            stream: 11,
            token: 17,
            enabled: true,
        };
        for expected in [0, 1] {
            state.update_request(endpoint, request, now);
            let mic = state.request.as_mut().unwrap();
            mic.shared = true;
            let samples = [i16::MIN; microphone::SAMPLES];
            mic.send(&sender, endpoint, &samples).unwrap();
            mic.shared = false;
            let mut packet = [0; microphone::PACKET_SIZE];
            let size = receiver.recv(&mut packet).unwrap();
            assert_eq!(
                microphone::decode(&packet[..size], request.token),
                Some((expected, samples))
            );
        }
    }

    #[test]
    fn microphone_consent_is_scoped_to_one_live_request() {
        let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 49151);
        let other = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 49152);
        let now = Instant::now();
        let mut state = RuntimeState::stopped();
        let request = Request {
            stream: 7,
            token: 9,
            enabled: true,
        };
        state.update_request(endpoint, request, now);
        assert!(state.request.is_none());
        state.status = ReceiverStatus::Receiving;
        state.active = Some((endpoint, now));
        state.stream = request.stream;
        state.update_request(other, request, now);
        state.update_request(
            endpoint,
            Request {
                stream: 8,
                ..request
            },
            now,
        );
        assert!(state.request.is_none());
        state.update_request(endpoint, request, now);
        assert!(!state.request.as_ref().unwrap().shared);
        state.request.as_mut().unwrap().shared = true;
        state.update_request(endpoint, request, now);
        assert!(state.request.as_ref().unwrap().shared);
        state.update_request(
            endpoint,
            Request {
                token: 12,
                ..request
            },
            now,
        );
        assert!(!state.request.as_ref().unwrap().shared);
        state.update_request(endpoint, request, now);
        state.update_request(
            endpoint,
            Request {
                enabled: false,
                ..request
            },
            now,
        );
        assert!(state.request.is_none());
        state.update_request(endpoint, request, now);
        let later = now + Duration::from_secs(1);
        state.active = Some((endpoint, later));
        assert_eq!(state.current_endpoint(later), Some(endpoint));
        assert!(state.request.is_none());
        state.update_request(endpoint, request, later);
        state.clear_sender();
        assert!(state.request.is_none());
    }

    #[test]
    fn silence_expires_both_the_sender_and_media_controls() {
        let endpoint = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 49151);
        let mut runtime = RuntimeState::stopped();
        let now = Instant::now();
        runtime.status = ReceiverStatus::Receiving;
        runtime.active = Some((endpoint, now));
        assert_eq!(runtime.current_endpoint(now), Some(endpoint));
        assert_eq!(runtime.current_endpoint(now + Duration::from_secs(1)), None);
        assert_eq!(runtime.active, None);
        assert_eq!(runtime.status, ReceiverStatus::Listening);
    }

    #[test]
    fn forgetting_a_sender_revokes_the_media_endpoint_immediately() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("peers");
        let service = ReceiverService::new(path.clone(), directory.path().join("settings"));
        let ip = Ipv4Addr::LOCALHOST;
        assert!(!service.allowlist.accepts_or_requests(ip));
        service.approve("127.0.0.1").unwrap();
        with_runtime(&service.runtime, |runtime| {
            runtime.status = ReceiverStatus::Receiving;
            runtime.active = Some((SocketAddrV4::new(ip, 49151), Instant::now()));
        });
        service.forget("127.0.0.1").unwrap();
        assert!(service.runtime.lock().unwrap().active.is_none());
        assert!(PeerAllowlist::load(path).snapshot().1.is_empty());
    }

    #[test]
    fn failed_audio_approval_does_not_grant_access_in_memory() {
        let directory = tempfile::tempdir().unwrap();
        let list = PeerAllowlist::load(directory.path().to_owned());
        let ip = Ipv4Addr::LOCALHOST;
        assert!(!list.accepts_or_requests(ip));
        assert!(list.approve(ip).is_err());
        assert!(!list.accepts_or_requests(ip));
        assert_eq!(list.snapshot(), (Some(ip), vec![]));
    }

    #[test]
    fn busy_port_does_not_replace_the_last_working_settings() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings");
        save_settings(&path, 49151, 120, 45).unwrap();
        let service = ReceiverService::new(directory.path().join("peers"), path.clone());
        let occupied = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let error = service
            .start(occupied.local_addr().unwrap().port(), 200)
            .unwrap_err();
        assert!(error.contains("bind UDP port"));
        assert_eq!(load_settings(&path), (49151, 120, 45));
        service.set_volume(67).unwrap();
        assert_eq!(load_settings(&path), (49151, 120, 67));
    }
}
