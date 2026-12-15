use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
use uuid::Uuid;

pub const DEFAULT_LISTEN_PORT: u16 = 4242;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShortcutModifier {
    Control,
    Meta,
}

#[allow(clippy::derivable_impls)]
impl Default for ShortcutModifier {
    fn default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Meta
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::Control
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClipboardShortcuts {
    pub copy: ShortcutModifier,
    pub paste: ShortcutModifier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(Uuid);

impl DeviceId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    pub const fn from_uuid(value: Uuid) -> Self {
        Self(value)
    }

    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }

    pub const fn into_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for DeviceId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for DeviceId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

impl From<Uuid> for DeviceId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl From<DeviceId> for Uuid {
    fn from(value: DeviceId) -> Self {
        value.0
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Edge {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerConfig {
    pub id: DeviceId,
    #[serde(default)]
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub edge: Edge,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_source: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_source: Option<u32>,
}

impl PeerConfig {
    pub fn new(address: impl Into<String>, edge: Edge) -> Self {
        Self {
            id: DeviceId::new(),
            name: String::new(),
            address: address.into(),
            edge,
            enabled: true,
            monitor_id: None,
            local_source: None,
            remote_source: None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PeerStatus {
    Disabled,
    #[default]
    Disconnected,
    Connecting,
    AwaitingApproval,
    AwaitingLogin,
    SecureLogin,
    Connected,
    SendingInput,
    ReceivingInput,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSnapshot {
    pub config: PeerConfig,
    #[serde(default)]
    pub status: PeerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
}

impl From<PeerConfig> for PeerSnapshot {
    fn from(config: PeerConfig) -> Self {
        let status = if config.enabled {
            PeerStatus::Disconnected
        } else {
            PeerStatus::Disabled
        };
        Self {
            config,
            status,
            error: None,
            last_seen_ms: None,
            latency_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub request_id: Uuid,
    pub device_id: DeviceId,
    pub device_name: String,
    pub address: String,
    pub requested_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppSettings {
    pub device_id: DeviceId,
    pub device_name: String,
    pub listen_port: u16,
    pub clipboard_enabled: bool,
    pub clipboard_shortcuts: ClipboardShortcuts,
    pub swap_command_control: bool,
    pub windows_layout_switch: bool,
    pub linear_mouse_movement: bool,
    pub predict_mouse_movement: bool,
    pub bluetooth_mouse: bool,
    pub bluetooth_keyboard: bool,
    pub mirror_media_keys: bool,
    pub windows_text_shortcuts: bool,
    pub windows_russian_layout: bool,
    pub approved_device_ids: Vec<DeviceId>,
    pub peers: Vec<PeerConfig>,
}

impl AppSettings {
    pub fn is_approved(&self, device_id: DeviceId) -> bool {
        self.approved_device_ids.contains(&device_id)
    }

    pub fn approve(&mut self, device_id: DeviceId) -> bool {
        if self.is_approved(device_id) {
            return false;
        }
        self.approved_device_ids.push(device_id);
        true
    }

    pub fn peer(&self, device_id: DeviceId) -> Option<&PeerConfig> {
        self.peers.iter().find(|peer| peer.id == device_id)
    }

    pub fn peer_mut(&mut self, device_id: DeviceId) -> Option<&mut PeerConfig> {
        self.peers.iter_mut().find(|peer| peer.id == device_id)
    }

    pub fn remove_peer(&mut self, device_id: DeviceId) -> Option<PeerConfig> {
        let index = self.peers.iter().position(|peer| peer.id == device_id)?;
        Some(self.peers.remove(index))
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            device_id: DeviceId::new(),
            device_name: default_device_name(),
            listen_port: DEFAULT_LISTEN_PORT,
            clipboard_enabled: true,
            clipboard_shortcuts: ClipboardShortcuts::default(),
            swap_command_control: false,
            windows_layout_switch: true,
            linear_mouse_movement: true,
            predict_mouse_movement: true,
            bluetooth_mouse: false,
            bluetooth_keyboard: false,
            mirror_media_keys: false,
            windows_text_shortcuts: false,
            windows_russian_layout: false,
            approved_device_ids: Vec::new(),
            peers: Vec::new(),
        }
    }
}

fn default_enabled() -> bool {
    true
}

fn default_device_name() -> String {
    ["COMPUTERNAME", "HOSTNAME"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .map(|name| name.trim().to_owned())
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "Mac Mirror".to_owned())
}
