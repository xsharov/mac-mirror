use std::path::PathBuf;
use std::time::Instant;

use crate::{
    file_bridge::FileBridgeEvent,
    file_transfer::NormalizedRelativePath,
    protocol::{FileOfferItem, FileTransferTrigger as WireFileTransferTrigger},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileTransferDirection {
    Outgoing,
    Incoming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileTransferTrigger {
    Clipboard,
    DragDrop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileTransferStatus {
    Preparing,
    Connecting,
    Transferring,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTransferSnapshot {
    pub id: String,
    pub direction: FileTransferDirection,
    pub trigger: FileTransferTrigger,
    pub status: FileTransferStatus,
    pub peer_name: String,
    pub display_name: String,
    pub item_count: usize,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub current_path: String,
    pub destination: String,
    pub error: String,
}

struct ManagedFileTransfer {
    binding: TransferBinding,
    peer_id: DeviceId,
    snapshot: FileTransferSnapshot,
    cancellation: CancellationToken,
    clipboard_epoch: Option<u64>,
    finalized: bool,
    role: ManagedFileTransferRole,
    order: u64,
}

impl ManagedFileTransfer {
    fn finalize(&mut self) {
        self.finalized = true;
        self.cancellation.cancel();
        if let ManagedFileTransferRole::Outgoing {
            paths, prepared, ..
        } = &mut self.role
        {
            *paths = None;
            *prepared = None;
        }
    }
}

enum ManagedFileTransferRole {
    Outgoing {
        paths: Option<Vec<PathBuf>>,
        preparing: bool,
        prepared: Option<Arc<PreparedTransfer>>,
        accepted: bool,
        started: bool,
        attempts: u8,
    },
    Incoming {
        items: Vec<FileOfferItem>,
        destination: Option<PathBuf>,
        started: bool,
        attempts: u8,
        shelf_updated_at: Option<Instant>,
    },
}

include!("files/manager.rs");
include!("files/handoff.rs");
include!("files/retry.rs");
include!("files/inbound.rs");
include!("files/completion.rs");
include!("files/state.rs");
include!("files/clipboard.rs");
include!("files/shelf.rs");
include!("files/shelf_reopen.rs");
include!("files/helpers.rs");
