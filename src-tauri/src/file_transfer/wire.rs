use bincode::Options;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use super::{
    CancellationToken, NormalizedRelativePath, Sha256Digest, TransferError, TransferId,
    TransferManifest,
};

const MAX_WIRE_RECORD_SIZE: usize = 16 * 1024 * 1024;
const WIRE_IO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeOffset {
    pub path: NormalizedRelativePath,
    pub offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SenderRecord {
    Manifest {
        transfer_id: TransferId,
        manifest: TransferManifest,
    },
    FileStart {
        transfer_id: TransferId,
        path: NormalizedRelativePath,
        offset: u64,
    },
    Chunk {
        transfer_id: TransferId,
        path: NormalizedRelativePath,
        offset: u64,
        data: Vec<u8>,
    },
    FileEnd {
        transfer_id: TransferId,
        path: NormalizedRelativePath,
        sha256: Sha256Digest,
    },
    Complete {
        transfer_id: TransferId,
    },
    Cancelled {
        transfer_id: TransferId,
    },
    Failed {
        transfer_id: TransferId,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReceiverRecord {
    Accepted {
        transfer_id: TransferId,
        offsets: Vec<ResumeOffset>,
    },
    ChunkAccepted {
        transfer_id: TransferId,
        path: NormalizedRelativePath,
        next_offset: u64,
    },
    FileCompleted {
        transfer_id: TransferId,
        path: NormalizedRelativePath,
    },
    Completed {
        transfer_id: TransferId,
    },
    Cancelled {
        transfer_id: TransferId,
    },
    Failed {
        transfer_id: TransferId,
        message: String,
    },
}

pub async fn write_sender_record<W: AsyncWrite + Unpin>(
    writer: &mut W,
    record: &SenderRecord,
) -> Result<(), TransferError> {
    write_record(writer, record).await
}

pub async fn read_sender_record<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<SenderRecord, TransferError> {
    read_record(reader).await
}

pub async fn write_receiver_record<W: AsyncWrite + Unpin>(
    writer: &mut W,
    record: &ReceiverRecord,
) -> Result<(), TransferError> {
    write_record(writer, record).await
}

pub async fn read_receiver_record<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<ReceiverRecord, TransferError> {
    read_record(reader).await
}

pub(super) async fn next_sender_record<R: AsyncRead + Unpin>(
    reader: &mut R,
    cancellation: &CancellationToken,
) -> Result<SenderRecord, TransferError> {
    tokio::select! {
        record = read_sender_record(reader) => record,
        _ = cancellation.cancelled() => Err(TransferError::Cancelled),
    }
}

pub(super) async fn next_receiver_record<R: AsyncRead + Unpin>(
    reader: &mut R,
    cancellation: &CancellationToken,
) -> Result<ReceiverRecord, TransferError> {
    tokio::select! {
        record = read_receiver_record(reader) => record,
        _ = cancellation.cancelled() => Err(TransferError::Cancelled),
    }
}

pub(super) fn sender_protocol_error<T>(
    id: TransferId,
    record: SenderRecord,
) -> Result<T, TransferError> {
    match record {
        SenderRecord::Cancelled { transfer_id } if transfer_id == id => {
            Err(TransferError::Cancelled)
        }
        SenderRecord::Failed {
            transfer_id,
            message,
        } if transfer_id == id => Err(TransferError::RemoteFailed(message)),
        _ => Err(TransferError::Protocol(
            "unexpected sender record".to_owned(),
        )),
    }
}

pub(super) fn receiver_protocol_error<T>(
    id: TransferId,
    record: ReceiverRecord,
) -> Result<T, TransferError> {
    match record {
        ReceiverRecord::Cancelled { transfer_id } if transfer_id == id => {
            Err(TransferError::Cancelled)
        }
        ReceiverRecord::Failed {
            transfer_id,
            message,
        } if transfer_id == id => Err(TransferError::RemoteFailed(message)),
        _ => Err(TransferError::Protocol(
            "unexpected receiver record".to_owned(),
        )),
    }
}

async fn write_record<W, T>(writer: &mut W, record: &T) -> Result<(), TransferError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_WIRE_RECORD_SIZE as u64)
        .serialize(record)
        .map_err(|error| TransferError::Serialization(error.to_string()))?;
    if bytes.len() > MAX_WIRE_RECORD_SIZE {
        return Err(TransferError::Protocol(
            "wire record is too large".to_owned(),
        ));
    }
    timeout(WIRE_IO_TIMEOUT, async {
        writer
            .write_all(&(bytes.len() as u32).to_be_bytes())
            .await?;
        writer.write_all(&bytes).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| TransferError::NetworkTimeout("wire write"))?
    .map_err(TransferError::NetworkIo)?;
    Ok(())
}

async fn read_record<R, T>(reader: &mut R) -> Result<T, TransferError>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut header = [0_u8; 4];
    timeout(WIRE_IO_TIMEOUT, reader.read_exact(&mut header))
        .await
        .map_err(|_| TransferError::NetworkTimeout("wire read"))?
        .map_err(TransferError::NetworkIo)?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_WIRE_RECORD_SIZE {
        return Err(TransferError::Protocol(
            "invalid wire record length".to_owned(),
        ));
    }
    let mut bytes = vec![0_u8; length];
    timeout(WIRE_IO_TIMEOUT, reader.read_exact(&mut bytes))
        .await
        .map_err(|_| TransferError::NetworkTimeout("wire read"))?
        .map_err(TransferError::NetworkIo)?;
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(length as u64)
        .reject_trailing_bytes()
        .deserialize(&bytes)
        .map_err(|error| TransferError::Serialization(error.to_string()))
}
