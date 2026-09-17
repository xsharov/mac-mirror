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
    pub active_peer: Option<DeviceId>,
    pub controlled_by: Option<DeviceId>,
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
            active_peer: None,
            controlled_by: None,
            last_error: None,
        }
    }
}

pub(crate) enum EngineCommand {
    GetSnapshot(Sender<EngineSnapshot>),
    AddPeer(PeerConfig, Sender<Result<DeviceId, String>>),
    UpdatePeer(PeerConfig, Sender<Result<(), String>>),
    RemovePeer(DeviceId, Sender<Result<(), String>>),
    Approve(DeviceId, Sender<Result<(), String>>),
    Reject(DeviceId, Sender<Result<(), String>>),
    UpdateSettings {
        device_name: String,
        listen_port: u16,
        clipboard_enabled: bool,
        clipboard_shortcuts: ClipboardShortcuts,
        windows_layout_switch: bool,
        reply: Sender<Result<(), String>>,
    },
    Release,
    Shutdown,
    ShutdownAndWait(Sender<()>),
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

    pub(crate) fn send(&self, command: EngineCommand) -> Result<(), String> {
        self.tx
            .send(command)
            .map_err(|_| "input engine stopped".to_owned())
    }

    pub fn shutdown_and_wait(&self) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        let wait = match self.tx.send(EngineCommand::ShutdownAndWait(reply_tx)) {
            Ok(()) => reply_rx
                .recv_timeout(Duration::from_secs(10))
                .map_err(|_| "input engine did not stop".to_owned()),
            Err(_) => Ok(()),
        };
        let worker = self
            .worker
            .lock()
            .map_err(|_| "input engine thread lock is poisoned".to_owned())?
            .take();
        if let Some(worker) = worker {
            worker
                .join()
                .map_err(|_| "input engine thread panicked".to_owned())?;
        }
        wait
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
    key_id: DeviceId,
    remote_device_id: DeviceId,
    outbound: bool,
    address: SocketAddr,
    udp_address: SocketAddr,
    session_id: SessionId,
    control_tx: tokio_mpsc::Sender<WireMessage>,
    last_seen: std::time::Instant,
}

enum NetworkEvent {
    InboundHello {
        hello: Hello,
        address: SocketAddr,
        writer: WriteHalf<TcpStream>,
        reader: ReadHalf<TcpStream>,
        admission: AdmissionPermit,
    },
    Connected(Connection),
    Wire(DeviceId, SessionId, WireMessage),
    ConnectFailed(DeviceId, String),
    Rejected(DeviceId, String),
    Disconnected(DeviceId, SessionId, String),
    Input(SocketAddr, InputDatagram),
    ListenerError(String),
}

#[derive(Clone)]
struct Hello {
    device_id: DeviceId,
    device_name: String,
    udp_port: u16,
}

struct PendingConnection {
    hello: Hello,
    address: SocketAddr,
    writer: WriteHalf<TcpStream>,
    reader: ReadHalf<TcpStream>,
    requested_at: std::time::Instant,
    _admission: AdmissionPermit,
}

struct ControlState {
    active_peer: DeviceId,
    transfer_id: TransferId,
    acknowledged: bool,
    pressed_keys: HashSet<u32>,
}

struct ReceivingState {
    device_id: DeviceId,
    transfer_id: TransferId,
    return_handle: CaptureHandle,
    last_reliable_sequence: Option<u64>,
    pressed_buttons: HashSet<u32>,
    layout_switch: LayoutSwitchState,
    shortcut_state: ClipboardShortcutState,
}

struct Engine {
    store: ConfigStore,
    settings: AppSettings,
    command_rx: Receiver<EngineCommand>,
    snapshot: EngineSnapshot,
    capture: Option<CaptureService>,
    emulation: Option<EmulationService>,
    clipboard: Option<ClipboardService>,
    connections: HashMap<DeviceId, Connection>,
    pending: HashMap<DeviceId, PendingConnection>,
    control: Option<ControlState>,
    receiving: Option<ReceivingState>,
    capture_handles: HashMap<CaptureHandle, DeviceId>,
    next_handle: CaptureHandle,
    next_sequence: u64,
    event_rx: tokio_mpsc::Receiver<NetworkEvent>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
    udp_sender: Option<tokio_mpsc::UnboundedSender<(SocketAddr, protocol::EncodedInputDatagram)>>,
    monitor_tx: Sender<(String, u16)>,
    shutdown_reply: Option<Sender<()>>,
    shutting_down: bool,
}

include!("engine/lifecycle.rs");

include!("engine/services.rs");

include!("engine/layout.rs");

include!("engine/shortcuts.rs");

include!("engine/io.rs");

include!("engine/peers.rs");

include!("engine/state.rs");

include!("engine/network.rs");

include!("engine/helpers.rs");
