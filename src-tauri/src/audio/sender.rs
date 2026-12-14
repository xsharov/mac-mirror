use super::capture::{AudioBlock, CaptureStream};
mod mic;
use crate::protocol::PlaybackKey;
use audio_mirror_wire::{
    MediaCommand, PACKET_BYTES, PacketHeader, StereoBlock, decode_media_command, encode_packet,
    microphone,
};
use objc2_foundation::{NSBundle, NSString};
use serde::Serialize;
use std::ffi::{c_char, c_void};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static STREAM_NONCE: AtomicU64 = AtomicU64::new(1);
static MEDIA_REMOTE_SENDER: OnceLock<Result<MediaRemoteSender, String>> = OnceLock::new();

type MediaRemoteSender = unsafe extern "C" fn(i32, *const c_void) -> u8;

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

pub struct SenderService {
    worker: Mutex<Option<SenderWorker>>,
    runtime: Arc<Mutex<RuntimeState>>,
    target: Mutex<Option<SocketAddrV4>>,
}

struct SenderWorker {
    stop: Arc<AtomicBool>,
    audio_thread: JoinHandle<()>,
    control_thread: JoinHandle<()>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum SenderStatus {
    Stopped,
    Capturing,
    Error,
}

struct RuntimeState {
    stream: u32,
    isolated: bool,
    microphone: Option<u32>,
    microphone_live: bool,
    microphone_error: Option<String>,
    status: SenderStatus,
    destination: Option<String>,
    sent_packets: u64,
    last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SenderSnapshot {
    microphone_issue: Option<super::virtual_input::SetupIssue>,
    microphone_isolated: bool,
    microphone_session: Option<String>,
    microphone_enabled: bool,
    microphone_live: bool,
    microphone_error: Option<String>,
    status: SenderStatus,
    destination: Option<String>,
    sent_packets: u64,
    last_error: Option<String>,
}

impl SenderService {
    pub fn new() -> Self {
        Self {
            worker: Mutex::new(None),
            runtime: Arc::new(Mutex::new(RuntimeState::stopped())),
            target: Mutex::new(None),
        }
    }

    pub fn configure(&self, host: &str, port: &str) {
        let destination = port
            .trim()
            .parse::<u16>()
            .ok()
            .and_then(|port| parse_destination(host, port).ok());
        *self
            .target
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = destination;
    }

    pub fn start(&self, host: &str, port: u16) -> Result<(), String> {
        let result = parse_destination(host, port).and_then(|destination| {
            self.remember_target(destination);
            self.start_destination(destination)
        });
        if let Err(error) = &result
            && !self.is_running()
        {
            fail(&self.runtime, error.clone());
        }
        result
    }

    pub fn toggle(&self) -> Result<bool, String> {
        if self.is_running() {
            self.stop()?;
            return Ok(false);
        }
        let destination = self
            .target
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .cloned()
            .ok_or_else(|| "enter a Windows IPv4 address and UDP port before starting".to_owned());
        let result = destination.and_then(|destination| self.start_destination(destination));
        if let Err(error) = &result
            && !self.is_running()
        {
            fail(&self.runtime, error.clone());
        }
        result.map(|_| true)
    }

    pub fn is_running(&self) -> bool {
        self.worker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(SenderWorker::is_running)
    }

    fn remember_target(&self, destination: SocketAddrV4) {
        *self
            .target
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(destination);
    }

    fn start_destination(&self, destination: SocketAddrV4) -> Result<(), String> {
        let mut worker_slot = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if worker_slot.as_ref().is_some_and(SenderWorker::is_running) {
            return Err("sender is already running".to_owned());
        }
        if let Some(previous) = worker_slot.take() {
            let _ = stop_worker(previous);
        }
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .map_err(|error| format!("could not open UDP sender: {error}"))?;
        socket
            .connect(destination)
            .map_err(|error| format!("could not select Windows receiver: {error}"))?;
        let control_socket = socket
            .try_clone()
            .map_err(|error| format!("could not prepare UDP media controls: {error}"))?;
        control_socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .map_err(|error| format!("could not configure UDP media controls: {error}"))?;
        let capture = CaptureStream::start().map_err(|error| {
            if error.is_permission_denied() {
                "System Audio Recording permission was denied. Enable it in System Settings > Privacy & Security.".to_owned()
            } else {
                error.to_string()
            }
        })?;
        let stop = Arc::new(AtomicBool::new(false));
        let header = new_stream_header();
        let runtime = Arc::clone(&self.runtime);
        {
            let mut state = runtime.lock().unwrap_or_else(|error| error.into_inner());
            *state = RuntimeState {
                stream: header.ssrc,
                isolated: capture.isolated,
                microphone: None,
                microphone_live: false,
                microphone_error: None,
                status: SenderStatus::Capturing,
                destination: Some(destination.to_string()),
                sent_packets: 0,
                last_error: None,
            };
        }
        let control_stop = Arc::clone(&stop);
        let control_runtime = Arc::clone(&runtime);
        let control_thread = thread::Builder::new()
            .name("audio-mirror-media-controls".to_owned())
            .spawn(move || control_loop(control_socket, destination, control_stop, control_runtime))
            .map_err(|error| format!("could not start UDP media controls: {error}"))?;
        let audio_stop = Arc::clone(&stop);
        let audio_thread = match thread::Builder::new()
            .name("audio-mirror-udp-sender".to_owned())
            .spawn(move || send_loop(capture, socket, audio_stop, runtime, header))
        {
            Ok(thread) => thread,
            Err(error) => {
                stop.store(true, Ordering::Release);
                let _ = control_thread.join();
                return Err(format!("could not start UDP sender: {error}"));
            }
        };
        *worker_slot = Some(SenderWorker {
            stop,
            audio_thread,
            control_thread,
        });
        Ok(())
    }

    pub fn set_microphone(&self, enabled: bool, session: Option<String>) -> Result<(), String> {
        if enabled {
            super::virtual_input::device()?;
        }
        let mut state = self.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if enabled {
            if state.status != SenderStatus::Capturing || session != Some(state.stream.to_string())
            {
                return Err("Start the audio stream first.".into());
            }
            if !state.isolated {
                return Err("Cannot isolate the Windows microphone. Restart the stream.".into());
            }
            state
                .microphone
                .get_or_insert_with(|| rand::random::<u32>().max(1));
        } else {
            state.microphone = None;
            state.microphone_live = false;
        }
        state.microphone_error = None;
        Ok(())
    }

    pub fn stop(&self) -> Result<(), String> {
        let mut slot = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let result = slot.take().map_or(Ok(()), stop_worker);
        let mut state = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.status = SenderStatus::Stopped;
        state.microphone = None;
        state.microphone_live = false;
        state.destination = None;
        state.last_error = None;
        result
    }

    pub fn snapshot(&self, inspect_microphone: bool) -> SenderSnapshot {
        let microphone_issue = if inspect_microphone {
            super::virtual_input::check_device().err()
        } else {
            None
        };
        let state = self
            .runtime
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        SenderSnapshot {
            microphone_issue,
            microphone_isolated: state.isolated,
            microphone_session: (state.status == SenderStatus::Capturing)
                .then(|| state.stream.to_string()),
            microphone_enabled: state.microphone.is_some(),
            microphone_live: state.microphone_live,
            microphone_error: state.microphone_error.clone(),
            status: state.status,
            destination: state.destination.clone(),
            sent_packets: state.sent_packets,
            last_error: state.last_error.clone(),
        }
    }
}

fn stop_worker(worker: SenderWorker) -> Result<(), String> {
    worker.stop.store(true, Ordering::Release);
    let audio_result = worker.audio_thread.join();
    let control_result = worker.control_thread.join();
    if audio_result.is_err() || control_result.is_err() {
        return Err("sender thread stopped unexpectedly".to_owned());
    }
    Ok(())
}

impl Drop for SenderService {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl SenderWorker {
    fn is_running(&self) -> bool {
        !self.audio_thread.is_finished() && !self.control_thread.is_finished()
    }
}

impl RuntimeState {
    fn stopped() -> Self {
        Self {
            stream: 0,
            isolated: false,
            microphone: None,
            microphone_live: false,
            microphone_error: None,
            status: SenderStatus::Stopped,
            destination: None,
            sent_packets: 0,
            last_error: None,
        }
    }
}

fn parse_destination(host: &str, port: u16) -> Result<SocketAddrV4, String> {
    if port == 0 {
        return Err("UDP port must be between 1 and 65535".to_owned());
    }
    let ip = host
        .trim()
        .parse::<Ipv4Addr>()
        .map_err(|_| format!("invalid Windows IPv4 address: {host}"))?;
    Ok(SocketAddrV4::new(ip, port))
}

fn send_loop(
    mut capture: CaptureStream,
    socket: UdpSocket,
    stop: Arc<AtomicBool>,
    runtime: Arc<Mutex<RuntimeState>>,
    mut header: PacketHeader,
) {
    let mut packet = [0_u8; PACKET_BYTES];
    while !stop.load(Ordering::Acquire) {
        let block = match capture.recv_timeout(Duration::from_millis(100)) {
            Ok(block) => block,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                fail(
                    &runtime,
                    "system audio capture stopped unexpectedly".to_owned(),
                );
                break;
            }
        };
        let frames = pcm16(block);
        if let Err(error) = encode_packet(header, &frames, &mut packet) {
            fail(&runtime, error.to_string());
            break;
        }
        match socket.send(&packet) {
            Ok(PACKET_BYTES) => {
                let mut state = runtime.lock().unwrap_or_else(|error| error.into_inner());
                state.sent_packets = state.sent_packets.saturating_add(1);
            }
            Ok(actual) => {
                fail(
                    &runtime,
                    format!("UDP sender wrote {actual} of {PACKET_BYTES} bytes"),
                );
                break;
            }
            Err(error) => {
                fail(&runtime, format!("UDP send failed: {error}"));
                break;
            }
        }
        header.sequence = header.sequence.wrapping_add(1);
        header.timestamp = header.timestamp.wrapping_add(240);
    }
    let was_stopping = stop.swap(true, Ordering::AcqRel);
    if let Err(error) = capture.stop()
        && !was_stopping
    {
        fail(&runtime, error.to_string());
    }
}

fn control_loop(
    socket: UdpSocket,
    receiver: SocketAddrV4,
    stop: Arc<AtomicBool>,
    runtime: Arc<Mutex<RuntimeState>>,
) {
    let mut buffer = [0_u8; microphone::PACKET_SIZE + 1];
    let mut mic = mic::Controller::default();
    while !stop.load(Ordering::Acquire) {
        mic.tick(&socket, &runtime);
        match socket.recv_from(&mut buffer) {
            Ok((length, SocketAddr::V4(source))) if source == receiver => {
                if length == microphone::PACKET_SIZE {
                    mic.packet(&buffer[..length], &runtime);
                    continue;
                }
                let Ok(command) = decode_media_command(&buffer[..length]) else {
                    continue;
                };
                if let Err(error) = execute_media_command(command) {
                    set_runtime_error(&runtime, error);
                }
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock
                        | ErrorKind::TimedOut
                        | ErrorKind::Interrupted
                        | ErrorKind::ConnectionReset
                ) => {}
            Err(error) => {
                fail(&runtime, format!("UDP media controls failed: {error}"));
                stop.store(true, Ordering::Release);
                break;
            }
        }
    }
    mic.shutdown(&socket, &runtime);
}

pub fn execute_media_command(command: MediaCommand) -> Result<(), String> {
    execute_playback(match command {
        MediaCommand::PlayPause => PlaybackKey::PlayPause,
        MediaCommand::Next => PlaybackKey::Next,
        MediaCommand::Previous => PlaybackKey::Previous,
    })
}

pub(crate) fn execute_playback(command: PlaybackKey) -> Result<(), String> {
    let sender = match MEDIA_REMOTE_SENDER.get_or_init(load_media_remote_sender) {
        Ok(sender) => *sender,
        Err(error) => return Err(error.clone()),
    };
    let accepted = unsafe { sender(media_remote_command(command), std::ptr::null()) };
    if accepted == 0 {
        return Err("the active media player rejected the command".to_owned());
    }
    Ok(())
}

fn load_media_remote_sender() -> Result<MediaRemoteSender, String> {
    let path = NSString::from_str("/System/Library/PrivateFrameworks/MediaRemote.framework/");
    let bundle = NSBundle::bundleWithPath(&path)
        .ok_or_else(|| "macOS MediaRemote framework is unavailable".to_owned())?;
    if !bundle.isLoaded() && !unsafe { bundle.load() } {
        return Err("could not load the macOS MediaRemote framework".to_owned());
    }
    let symbol = unsafe {
        dlsym(
            (-2_isize) as *mut c_void,
            c"MRMediaRemoteSendCommand".as_ptr(),
        )
    };
    if symbol.is_null() {
        return Err("macOS MediaRemote command API is unavailable".to_owned());
    }
    Ok(unsafe { std::mem::transmute::<*mut c_void, MediaRemoteSender>(symbol) })
}

const fn media_remote_command(command: PlaybackKey) -> i32 {
    match command {
        PlaybackKey::PlayPause => 2,
        PlaybackKey::Stop => 3,
        PlaybackKey::Next => 4,
        PlaybackKey::Previous => 5,
    }
}

#[test]
fn inspecting_the_local_microphone_setup_does_not_request_audio() {
    let service = SenderService::new();
    let idle = service.snapshot(false);
    assert!(idle.microphone_issue.is_none());
    let checked = service.snapshot(true);
    assert_eq!(checked.status, SenderStatus::Stopped);
    assert!(!checked.microphone_enabled);
    assert!(checked.microphone_session.is_none());
    if let Some(issue) = checked.microphone_issue {
        assert!(issue.message.contains("BlackHole"));
        println!("{}", issue.message);
    }
}

#[test]
fn playback_actions_match_media_remote_commands() {
    assert_eq!(media_remote_command(PlaybackKey::PlayPause), 2);
    assert_eq!(media_remote_command(PlaybackKey::Stop), 3);
    assert_eq!(media_remote_command(PlaybackKey::Next), 4);
    assert_eq!(media_remote_command(PlaybackKey::Previous), 5);
}

fn pcm16(source: AudioBlock) -> StereoBlock {
    let mut destination = [[0_i16; 2]; 240];
    for (source, target) in source.into_iter().zip(destination.iter_mut()) {
        target[0] = to_pcm16(source[0]);
        target[1] = to_pcm16(source[1]);
    }
    destination
}

fn to_pcm16(sample: f32) -> i16 {
    if sample >= 0.0 {
        (sample.min(1.0) * f32::from(i16::MAX)).round() as i16
    } else {
        (sample.max(-1.0) * 32_768.0).round() as i16
    }
}

fn new_stream_header() -> PacketHeader {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let nonce = STREAM_NONCE.fetch_add(1, Ordering::Relaxed);
    let seed = mix(time ^ nonce.rotate_left(19) ^ u64::from(std::process::id()));
    PacketHeader {
        sequence: seed as u16,
        timestamp: mix(seed) as u32,
        ssrc: (seed >> 32) as u32 | 1,
    }
}

fn mix(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn fail(runtime: &Mutex<RuntimeState>, message: String) {
    let mut state = runtime.lock().unwrap_or_else(|error| error.into_inner());
    state.status = SenderStatus::Error;
    state.last_error = Some(message);
}

fn set_runtime_error(runtime: &Mutex<RuntimeState>, message: String) {
    runtime
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .last_error = Some(message);
}
