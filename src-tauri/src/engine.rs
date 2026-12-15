use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::StreamExt;
mod admission;
mod bluetooth;
#[cfg(any(target_os = "macos", windows, test))]
pub(crate) mod boot;
#[cfg(target_os = "macos")]
mod mac_activity;
#[cfg(any(target_os = "macos", test))]
mod mac_keyboard;
#[cfg(target_os = "macos")]
mod mac_udp;
#[cfg(target_os = "macos")]
mod macos_pointer;
#[cfg(any(target_os = "macos", test))]
mod motion_prediction;
#[cfg(any(target_os = "macos", test))]
mod motion_queue;
mod motion_timing;
#[cfg(any(windows, target_os = "macos", test))]
mod playback;
#[cfg(any(target_os = "macos", test))]
mod pointer_motion;
#[cfg(any(windows, target_os = "macos"))]
mod priority;
#[cfg(any(target_os = "macos", test))]
mod russian_keys;
#[cfg(any(target_os = "macos", test))]
mod special_keys;
#[cfg(windows)]
mod wake;
#[cfg(windows)]
mod windows_media;
use admission::{AdmissionLimiter, AdmissionPermit, pending_has_capacity};
use input_capture::{CaptureEvent, CaptureHandle, InputCapture};
use input_emulation::{EmulationHandle, InputEmulation};
use rand::Rng;
use serde::Serialize;
use tokio::{
    io::{ReadHalf, WriteHalf},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{mpsc as tokio_mpsc, oneshot},
    task::LocalSet,
    time::{MissedTickBehavior, interval, sleep, timeout},
};

use crate::{
    clipboard::ClipboardService,
    config::ConfigStore,
    diagnostics::{self, Counter, Gauge, Queued, Span, Timing},
    file_bridge::{ClipboardContentKind, ClipboardGenerationArbiter, FileBridge},
    file_transfer::{
        CancellationToken, PreparedTransfer, ReceivedTransfer, TransferBinding,
        TransferId as FileTransferId, TransferProgress, TransferStage,
    },
    model::{
        AppSettings, ClipboardShortcuts, DeviceId, Edge, PeerConfig, PeerSnapshot, PeerStatus,
        PendingApproval, ShortcutModifier,
    },
    monitor,
    protocol::{self, InputDatagram, PROTOCOL_VERSION, SessionId, TransferId, WireMessage},
};

const CONTROL_QUEUE: usize = 256;
const INPUT_QUEUE: usize = 2048;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
const RECONNECT_MIN_DELAY: Duration = Duration::from_millis(350);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const PEER_STALE_AFTER: Duration = Duration::from_secs(7);
const PLATFORM_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineSnapshot {
    pub settings: AppSettings,
    pub peers: Vec<PeerSnapshot>,
    pub pending_approvals: Vec<PendingApproval>,
    pub local_addresses: Vec<String>,
    pub capture_ready: bool,
    pub emulation_ready: bool,
    pub bluetooth_mouse_status: &'static str,
    pub bluetooth_keyboard_status: &'static str,
    pub active_peer: Option<DeviceId>,
    pub controlled_by: Option<DeviceId>,
    pub transfers: Vec<FileTransferSnapshot>,
    pub recovery_notice: Option<String>,
    pub last_error: Option<String>,
}

impl EngineSnapshot {
    fn starting(settings: AppSettings) -> Self {
        let peers = settings
            .peers
            .iter()
            .cloned()
            .map(PeerSnapshot::from)
            .collect();
        Self {
            settings,
            peers,
            pending_approvals: Vec::new(),
            local_addresses: local_addresses(),
            capture_ready: false,
            emulation_ready: false,
            bluetooth_mouse_status: "off",
            bluetooth_keyboard_status: "off",
            active_peer: None,
            controlled_by: None,
            transfers: Vec::new(),
            recovery_notice: None,
            last_error: None,
        }
    }
}

pub(crate) enum EngineCommand {
    GetSnapshot(Sender<EngineSnapshot>),
    AddPeer(PeerConfig, Sender<Result<DeviceId, String>>),
    UpdatePeer(PeerConfig, Sender<Result<(), String>>),
    RemovePeer(DeviceId, Sender<Result<(), String>>),
    #[cfg(windows)]
    SetLoginKey(
        DeviceId,
        Option<boot::channel::Key>,
        Sender<Result<(), String>>,
    ),
    Approve(uuid::Uuid, Sender<Result<(), String>>),
    Reject(uuid::Uuid, Sender<Result<(), String>>),
    UpdateSettings(crate::SettingsRequest, Sender<Result<(), String>>),
    CancelFileTransfer(String, Sender<Result<(), String>>),
    OpenFileShelf(String, Sender<Result<(), String>>),
    AttachFileBridge(tauri::AppHandle, Sender<Result<(), String>>),
    Release(Sender<()>),
    Shutdown,
}

#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<EngineCommand>,
    worker: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
}

impl EngineHandle {
    pub fn start(store: ConfigStore, settings: AppSettings) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("lan-mouse-engine".to_owned())
            .spawn(move || engine_thread(store, settings, rx, ready_tx))
            .map_err(|error| error.to_string())?;
        let ready = ready_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "input engine failed to start".to_owned())?;
        if let Err(error) = ready {
            let _ = worker.join();
            return Err(error);
        }
        Ok(Self {
            tx,
            worker: Arc::new(Mutex::new(Some(worker))),
        })
    }

    pub fn request<T>(&self, build: impl FnOnce(Sender<T>) -> EngineCommand) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(build(tx))
            .map_err(|_| "input engine stopped")?;
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|_| "input engine did not respond".to_owned())
    }

    pub fn shutdown_and_wait(&self) -> Result<(), String> {
        self.shutdown_with_timeout(Duration::from_secs(10))
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> Result<(), String> {
        let _ = self.tx.send(EngineCommand::Shutdown);
        let mut slot = self
            .worker
            .lock()
            .map_err(|_| "input engine thread lock is poisoned".to_owned())?;
        let deadline = std::time::Instant::now() + timeout;
        while slot.as_ref().is_some_and(|worker| !worker.is_finished()) {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err("input engine did not stop".to_owned());
            }
            thread::sleep(remaining.min(Duration::from_millis(10)));
        }
        if let Some(worker) = slot.take() {
            worker
                .join()
                .map_err(|_| "input engine thread panicked".to_owned())?;
        }
        Ok(())
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        if Arc::strong_count(&self.worker) == 1 {
            let _ = self.tx.send(EngineCommand::Shutdown);
        }
    }
}

fn engine_thread(
    store: ConfigStore,
    settings: AppSettings,
    command_rx: Receiver<EngineCommand>,
    ready_tx: mpsc::SyncSender<Result<(), String>>,
) {
    #[cfg(any(windows, target_os = "macos"))]
    priority::configure_engine();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready_tx.send(Err(error.to_string()));
            return;
        }
    };
    let local = LocalSet::new();
    local.block_on(&runtime, async move {
        let mut engine = Engine::new(store, settings, command_rx).await;
        let _ = ready_tx.send(Ok(()));
        engine.run().await;
    });
}

struct Connection {
    login_only: bool,
    bluetooth: Option<Box<bluetooth::Link>>,
    key_id: DeviceId,
    remote_device_id: DeviceId,
    remote_device_name: String,
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    accepts_media_keys: bool,
    outbound: bool,
    address: SocketAddr,
    udp_address: SocketAddr,
    session_id: SessionId,
    control_tx: tokio_mpsc::Sender<WireMessage>,
    control_failed: std::cell::Cell<bool>,
    _tasks: ConnectionTasks,
    last_seen: std::time::Instant,
}

struct ConnectionTasks {
    reader: tokio::task::AbortHandle,
    writer: tokio::task::AbortHandle,
}

impl Drop for ConnectionTasks {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
    }
}

enum NetworkEvent {
    InboundHello {
        hello: Hello,
        address: SocketAddr,
        writer: WriteHalf<TcpStream>,
        reader: ReadHalf<TcpStream>,
        admission: AdmissionPermit,
    },
    ConnectResult(DeviceId, tokio::task::Id, Result<Connection, ConnectError>),
    Wire(DeviceId, SessionId, WireMessage),
    #[cfg(any(windows, test))]
    LocalMediaKey(protocol::PlaybackKey),
    Disconnected(DeviceId, SessionId, String),
    Input(SocketAddr, InputDatagram, motion_timing::Arrival),
    #[cfg(target_os = "macos")]
    BluetoothPacket(DeviceId, SessionId, bluetooth::Packet),
    #[cfg(windows)]
    BluetoothFeedback(DeviceId, SessionId, bluetooth::Feedback),
    #[cfg(any(target_os = "macos", test))]
    ReturnEdge(EmulationHandle),
    InboundTransfer {
        binding: crate::file_transfer::TransferBinding,
        address: SocketAddr,
        writer: WriteHalf<TcpStream>,
        reader: ReadHalf<TcpStream>,
        admission: AdmissionPermit,
    },
    TransferPrepared(Result<PreparedTransfer, String>, FileTransferId),
    TransferProgress(TransferProgress),
    TransferFinished(
        FileTransferId,
        Result<TransferTaskResult, TransferTaskError>,
    ),
    TransferRetry(FileTransferId, u8),
    TransferDeadline(FileTransferId, u8),
    ListenerError(String),
}

enum TransferTaskResult {
    Sent,
    Received(ReceivedTransfer),
}

struct TransferTaskError {
    message: String,
    retryable: bool,
}

#[derive(Clone)]
struct Hello {
    device_id: DeviceId,
    device_name: String,
    udp_port: u16,
    accepts_media_keys: bool,
}

struct PendingConnection {
    hello: Hello,
    address: SocketAddr,
    writer: WriteHalf<TcpStream>,
    reader: ReadHalf<TcpStream>,
    requested_at: std::time::Instant,
    requested_at_ms: u64,
    _admission: AdmissionPermit,
}

struct ControlState {
    #[cfg(target_os = "macos")]
    _activity: mac_activity::InputActivity,
    active_peer: DeviceId,
    transfer_id: TransferId,
    requested_at: tokio::time::Instant,
    acknowledged: bool,
    motion_idle_at: Option<tokio::time::Instant>,
    #[cfg(windows)]
    bluetooth_total: bluetooth::Total,
    #[cfg(windows)]
    last_reliable_sequence: Option<u64>,
    pressed_keys: HashSet<u32>,
    pending_inputs: Vec<protocol::InputEvent>,
}

struct ReceivingState {
    #[cfg(target_os = "macos")]
    _activity: mac_activity::InputActivity,
    device_id: DeviceId,
    transfer_id: TransferId,
    return_handle: CaptureHandle,
    last_reliable_sequence: Option<u64>,
    udp_timing: motion_timing::UdpTiming,
    #[cfg(target_os = "macos")]
    bluetooth_motion: bluetooth::Receiver,
    key_timing: motion_timing::KeyTiming,
    pressed_buttons: HashSet<u32>,
    layout_switch: LayoutSwitchState,
    shortcut_state: ClipboardShortcutState,
    deferred_file_paste: Option<FileTransferId>,
}

struct Engine {
    store: ConfigStore,
    settings: AppSettings,
    command_rx: Receiver<EngineCommand>,
    snapshot: EngineSnapshot,
    network_error: Option<String>,
    platform_error: Option<String>,
    clipboard_error: Option<String>,
    capture: Option<CaptureService>,
    #[cfg(windows)]
    capture_priority_attempts_left: u8,
    #[cfg(target_os = "macos")]
    capture_displays: Vec<pointer_motion::Bounds>,
    emulation: Option<EmulationService>,
    #[cfg(target_os = "macos")]
    playback_tx: Option<mpsc::SyncSender<protocol::PlaybackKey>>,
    clipboard: Option<ClipboardService>,
    file_bridge: Option<FileBridge>,
    connections: HashMap<DeviceId, Connection>,
    #[cfg(windows)]
    wake_targets: HashMap<DeviceId, wake::WakeTarget>,
    connecting: HashMap<DeviceId, ConnectAttempt>,
    file_transfers: HashMap<FileTransferId, ManagedFileTransfer>,
    next_file_transfer_order: u64,
    remote_clipboard_sequences: HashMap<DeviceId, (SessionId, u64)>,
    latest_clipboard_epoch: u64,
    active_file_clipboard: Option<FileTransferId>,
    clipboard_arbiter: ClipboardGenerationArbiter,
    pending: HashMap<uuid::Uuid, PendingConnection>,
    control: Option<ControlState>,
    receiving: Option<ReceivingState>,
    capture_handles: HashMap<CaptureHandle, DeviceId>,
    next_handle: CaptureHandle,
    next_sequence: u64,
    event_rx: tokio_mpsc::Receiver<NetworkEvent>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
    udp_sender:
        Option<tokio_mpsc::UnboundedSender<Queued<(SocketAddr, protocol::EncodedInputDatagram)>>>,
    network_tasks: Vec<tokio::task::AbortHandle>,
    monitor_tx: Sender<(String, u16)>,
    shutting_down: bool,
}

include!("engine/lifecycle.rs");

include!("engine/services.rs");

include!("engine/layout.rs");

include!("engine/shortcuts.rs");

include!("engine/files.rs");

include!("engine/io.rs");

include!("engine/control.rs");

include!("engine/transport.rs");

include!("engine/peers.rs");

include!("engine/state.rs");

include!("engine/network.rs");

include!("engine/helpers.rs");

#[cfg(test)]
mod session_tests;
