use std::collections::HashMap;

use tokio::fs::{self, File};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, SeekFrom};

use super::wire::{
    ReceiverRecord, ResumeOffset, SenderRecord, next_receiver_record, receiver_protocol_error,
    write_sender_record,
};
use super::{
    CancellationToken, MAX_CHUNK_SIZE, ManifestEntryKind, NormalizedRelativePath, PreparedTransfer,
    ProgressReporter, TrackingReporter, TransferError, TransferManifest, TransferStage, report,
    report_terminal, wire_error,
};

pub async fn send_prepared<R, W>(
    prepared: &PreparedTransfer,
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<TransferManifest, TransferError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let tracked = TrackingReporter::new(progress, prepared.manifest.total_bytes);
    let result = send_prepared_inner(prepared, reader, writer, cancellation, &tracked).await;
    if let Err(error) = &result
        && !error.is_retryable()
    {
        let record = match error {
            TransferError::Cancelled => SenderRecord::Cancelled {
                transfer_id: prepared.binding.transfer_id,
            },
            _ => SenderRecord::Failed {
                transfer_id: prepared.binding.transfer_id,
                message: wire_error(error),
            },
        };
        let _ = write_sender_record(writer, &record).await;
        let (bytes, total, path) = tracked.latest();
        report_terminal(
            progress,
            prepared.binding.transfer_id,
            bytes,
            total,
            path,
            error,
        );
    }
    result
}

async fn send_prepared_inner<R, W>(
    prepared: &PreparedTransfer,
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<TransferManifest, TransferError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    cancellation.check()?;
    let id = prepared.binding.transfer_id;
    write_sender_record(
        writer,
        &SenderRecord::Manifest {
            transfer_id: id,
            manifest: prepared.manifest.clone(),
        },
    )
    .await?;
    let offsets = match next_receiver_record(reader, cancellation).await? {
        ReceiverRecord::Accepted {
            transfer_id,
            offsets,
        } if transfer_id == id => validate_resume_offsets(&prepared.manifest, offsets)?,
        record => return receiver_protocol_error(id, record),
    };
    let mut transferred = offsets.values().try_fold(0_u64, |total, value| {
        total
            .checked_add(*value)
            .ok_or_else(|| TransferError::Protocol("resume byte count overflow".to_owned()))
    })?;
    report(
        progress,
        id,
        TransferStage::Transferring,
        transferred,
        prepared.manifest.total_bytes,
        None,
    );
    for entry in prepared
        .manifest
        .entries
        .iter()
        .filter(|entry| entry.kind == ManifestEntryKind::File)
    {
        cancellation.check()?;
        let offset = offsets[&entry.path];
        let source = &prepared.sources[&entry.path];
        validate_source(source, entry.size).await?;
        write_sender_record(
            writer,
            &SenderRecord::FileStart {
                transfer_id: id,
                path: entry.path.clone(),
                offset,
            },
        )
        .await?;
        let mut file = File::open(source).await?;
        file.seek(SeekFrom::Start(offset)).await?;
        let mut position = offset;
        let mut buffer = vec![0_u8; MAX_CHUNK_SIZE];
        while position < entry.size {
            cancellation.check()?;
            let remaining = usize::try_from((entry.size - position).min(MAX_CHUNK_SIZE as u64))
                .map_err(|_| TransferError::SourceChanged(source.clone()))?;
            let count = tokio::select! {
                result = file.read(&mut buffer[..remaining]) => result?,
                _ = cancellation.cancelled() => return Err(TransferError::Cancelled),
            };
            if count == 0 {
                return Err(TransferError::SourceChanged(source.clone()));
            }
            write_sender_record(
                writer,
                &SenderRecord::Chunk {
                    transfer_id: id,
                    path: entry.path.clone(),
                    offset: position,
                    data: buffer[..count].to_vec(),
                },
            )
            .await?;
            position += count as u64;
            match next_receiver_record(reader, cancellation).await? {
                ReceiverRecord::ChunkAccepted {
                    transfer_id,
                    path,
                    next_offset,
                } if transfer_id == id && path == entry.path && next_offset == position => {}
                record => return receiver_protocol_error(id, record),
            }
            transferred += count as u64;
            report(
                progress,
                id,
                TransferStage::Transferring,
                transferred,
                prepared.manifest.total_bytes,
                Some(entry.path.clone()),
            );
        }
        let checksum = entry
            .sha256
            .ok_or_else(|| TransferError::InvalidManifest("file checksum is missing".to_owned()))?;
        write_sender_record(
            writer,
            &SenderRecord::FileEnd {
                transfer_id: id,
                path: entry.path.clone(),
                sha256: checksum,
            },
        )
        .await?;
        match next_receiver_record(reader, cancellation).await? {
            ReceiverRecord::FileCompleted { transfer_id, path }
                if transfer_id == id && path == entry.path => {}
            record => return receiver_protocol_error(id, record),
        }
        validate_source(source, entry.size).await?;
    }
    write_sender_record(writer, &SenderRecord::Complete { transfer_id: id }).await?;
    match next_receiver_record(reader, cancellation).await? {
        ReceiverRecord::Completed { transfer_id } if transfer_id == id => {}
        record => return receiver_protocol_error(id, record),
    }
    report(
        progress,
        id,
        TransferStage::Completed,
        prepared.manifest.total_bytes,
        prepared.manifest.total_bytes,
        None,
    );
    Ok(prepared.manifest.clone())
}

fn validate_resume_offsets(
    manifest: &TransferManifest,
    offsets: Vec<ResumeOffset>,
) -> Result<HashMap<NormalizedRelativePath, u64>, TransferError> {
    let expected = manifest
        .entries
        .iter()
        .filter(|entry| entry.kind == ManifestEntryKind::File)
        .map(|entry| (entry.path.clone(), entry.size))
        .collect::<HashMap<_, _>>();
    let mut validated = HashMap::new();
    for offset in offsets {
        let size = expected.get(&offset.path).ok_or_else(|| {
            TransferError::Protocol("resume response contains an unknown path".to_owned())
        })?;
        if offset.offset > *size || validated.insert(offset.path, offset.offset).is_some() {
            return Err(TransferError::Protocol("invalid resume offset".to_owned()));
        }
    }
    if validated.len() != expected.len() {
        return Err(TransferError::Protocol(
            "resume response is missing file offsets".to_owned(),
        ));
    }
    Ok(validated)
}

async fn validate_source(path: &std::path::Path, size: u64) -> Result<(), TransferError> {
    let metadata = fs::symlink_metadata(path).await?;
    if metadata.file_type().is_symlink() {
        return Err(TransferError::Symlink(path.to_path_buf()));
    }
    if !metadata.is_file() || metadata.len() != size {
        return Err(TransferError::SourceChanged(path.to_path_buf()));
    }
    Ok(())
}
