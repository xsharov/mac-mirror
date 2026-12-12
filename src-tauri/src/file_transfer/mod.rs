pub(crate) mod cleanup;
mod destination;
mod manifest;
mod receive_fs;
mod receiver;
mod sender;
mod space;
mod wire;

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;
use tokio::sync::Notify;
use uuid::Uuid;

pub use manifest::prepare_transfer;
pub use receiver::receive_offered_transfer;
#[cfg(test)]
pub use receiver::receive_transfer;
pub use sender::send_prepared;
#[allow(unused_imports)]
pub use wire::{
    ReceiverRecord, ResumeOffset, SenderRecord, read_receiver_record, read_sender_record,
    write_receiver_record, write_sender_record,
};

pub const FILE_TRANSFER_VERSION: u16 = 1;
pub const MAX_CHUNK_SIZE: usize = 1024 * 1024;
pub const MAX_MANIFEST_ENTRIES: usize = 100_000;
pub const MAX_RELATIVE_PATH_BYTES: usize = 4096;
pub type Sha256Digest = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TransferId(Uuid);

impl TransferId {
    pub fn random() -> Self {
        Self(Uuid::new_v4())
    }
}

impl FromStr for TransferId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

impl fmt::Display for TransferId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TransferToken([u8; 32]);

impl TransferToken {
    pub fn random() -> Self {
        let mut bytes = [0_u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        Self(bytes)
    }
}

impl fmt::Debug for TransferToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TransferToken([redacted])")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferBinding {
    pub session_id: u64,
    pub transfer_id: TransferId,
    pub token: TransferToken,
}

impl TransferBinding {
    pub fn random(session_id: u64) -> Self {
        Self {
            session_id,
            transfer_id: TransferId::random(),
            token: TransferToken::random(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NormalizedRelativePath(String);

impl NormalizedRelativePath {
    pub fn parse(value: impl Into<String>) -> Result<Self, TransferError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_RELATIVE_PATH_BYTES {
            return Err(TransferError::InvalidPath(value));
        }
        for component in value.split('/') {
            validate_component(component).map_err(|_| TransferError::InvalidPath(value.clone()))?;
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn join_to(&self, root: &Path) -> PathBuf {
        self.0
            .split('/')
            .fold(root.to_path_buf(), |mut path, component| {
                path.push(component);
                path
            })
    }

    pub(super) fn child(&self, component: &str) -> Result<Self, TransferError> {
        validate_component(component)
            .map_err(|_| TransferError::InvalidPath(component.to_owned()))?;
        Self::parse(format!("{}/{}", self.0, component))
    }
}

impl fmt::Display for NormalizedRelativePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl Serialize for NormalizedRelativePath {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for NormalizedRelativePath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::parse(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ManifestEntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub path: NormalizedRelativePath,
    pub kind: ManifestEntryKind,
    pub size: u64,
    pub sha256: Option<Sha256Digest>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferedRoot {
    pub name: String,
    pub destination_name: Option<String>,
    pub is_directory: bool,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferManifest {
    pub version: u16,
    pub transfer_id: TransferId,
    pub entries: Vec<ManifestEntry>,
    pub total_bytes: u64,
}

impl TransferManifest {
    pub fn validate(&self) -> Result<(), TransferError> {
        manifest::validate_manifest(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransferStage {
    Preparing,
    Transferring,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferProgress {
    pub transfer_id: TransferId,
    pub stage: TransferStage,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub current_path: Option<NormalizedRelativePath>,
    pub message: Option<String>,
}

pub trait ProgressReporter: Send + Sync {
    fn report(&self, progress: TransferProgress);
}

impl<F> ProgressReporter for F
where
    F: Fn(TransferProgress) + Send + Sync,
{
    fn report(&self, progress: TransferProgress) {
        self(progress);
    }
}

#[derive(Clone, Default)]
pub struct CancellationToken {
    inner: Arc<CancellationState>,
}

#[derive(Default)]
struct CancellationState {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancellationToken {
    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::AcqRel) {
            self.inner.notify.notify_waiters();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }

    pub(super) fn check(&self) -> Result<(), TransferError> {
        if self.is_cancelled() {
            Err(TransferError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Error)]
pub enum TransferError {
    #[error("transfer was cancelled")]
    Cancelled,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("network I/O error: {0}")]
    NetworkIo(std::io::Error),
    #[error("network operation timed out: {0}")]
    NetworkTimeout(&'static str),
    #[error("wire serialization error: {0}")]
    Serialization(String),
    #[error("invalid relative path: {0}")]
    InvalidPath(String),
    #[error("invalid manifest: {0}")]
    InvalidManifest(String),
    #[error("unsupported file transfer version {0}")]
    UnsupportedVersion(u16),
    #[error("symbolic links are not supported: {0}")]
    Symlink(PathBuf),
    #[error("unsupported source file type: {0}")]
    UnsupportedFileType(PathBuf),
    #[error("source changed while preparing or sending: {0}")]
    SourceChanged(PathBuf),
    #[error("destination already exists with different content: {0}")]
    DestinationExists(PathBuf),
    #[error("not enough free space: {available} bytes available, {required} bytes required")]
    InsufficientSpace { required: u64, available: u64 },
    #[error("checksum mismatch for {0}")]
    ChecksumMismatch(NormalizedRelativePath),
    #[error("invalid transfer protocol record: {0}")]
    Protocol(String),
    #[error("remote transfer failed: {0}")]
    RemoteFailed(String),
}

impl TransferError {
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::NetworkIo(_) | Self::NetworkTimeout(_))
    }
}

pub struct PreparedTransfer {
    pub(super) binding: TransferBinding,
    pub(super) manifest: TransferManifest,
    pub(super) sources: HashMap<NormalizedRelativePath, PathBuf>,
    pub(super) root_paths: Vec<NormalizedRelativePath>,
}

impl PreparedTransfer {
    pub fn binding(&self) -> &TransferBinding {
        &self.binding
    }

    pub fn manifest(&self) -> &TransferManifest {
        &self.manifest
    }

    pub fn root_paths(&self) -> &[NormalizedRelativePath] {
        &self.root_paths
    }
}

#[derive(Clone, Debug)]
pub struct ReceivedTransfer {
    pub binding: TransferBinding,
    pub manifest: TransferManifest,
    pub destination: PathBuf,
}

pub(super) fn report(
    progress: &dyn ProgressReporter,
    transfer_id: TransferId,
    stage: TransferStage,
    bytes_transferred: u64,
    total_bytes: u64,
    current_path: Option<NormalizedRelativePath>,
) {
    progress.report(TransferProgress {
        transfer_id,
        stage,
        bytes_transferred,
        total_bytes,
        current_path,
        message: None,
    });
}

pub(super) fn report_terminal(
    progress: &dyn ProgressReporter,
    transfer_id: TransferId,
    bytes_transferred: u64,
    total_bytes: u64,
    current_path: Option<NormalizedRelativePath>,
    error: &TransferError,
) {
    progress.report(TransferProgress {
        transfer_id,
        stage: if matches!(error, TransferError::Cancelled) {
            TransferStage::Cancelled
        } else {
            TransferStage::Failed
        },
        bytes_transferred,
        total_bytes,
        current_path,
        message: Some(error.to_string()),
    });
}

pub(super) struct TrackingReporter<'a> {
    inner: &'a dyn ProgressReporter,
    latest: Mutex<(u64, u64, Option<NormalizedRelativePath>)>,
}

impl<'a> TrackingReporter<'a> {
    pub fn new(inner: &'a dyn ProgressReporter, total_bytes: u64) -> Self {
        Self {
            inner,
            latest: Mutex::new((0, total_bytes, None)),
        }
    }

    pub fn latest(&self) -> (u64, u64, Option<NormalizedRelativePath>) {
        self.latest.lock().expect("progress lock poisoned").clone()
    }
}

impl ProgressReporter for TrackingReporter<'_> {
    fn report(&self, progress: TransferProgress) {
        *self.latest.lock().expect("progress lock poisoned") = (
            progress.bytes_transferred,
            progress.total_bytes,
            progress.current_path.clone(),
        );
        self.inner.report(progress);
    }
}

pub(super) fn wire_error(error: &TransferError) -> String {
    error.to_string().chars().take(4096).collect()
}

fn validate_component(component: &str) -> Result<(), ()> {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.len() > 255
        || component.ends_with('.')
        || component.ends_with(' ')
        || component
            .chars()
            .any(|character| character.is_control() || "\\/:*?\"<>|".contains(character))
    {
        return Err(());
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || reserved_numbered_name(&stem, "COM")
        || reserved_numbered_name(&stem, "LPT")
    {
        return Err(());
    }
    Ok(())
}

fn reserved_numbered_name(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|number| {
        matches!(
            number,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
    })
}

#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod tests;
