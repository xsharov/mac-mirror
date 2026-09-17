use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::receive_fs::{partial_path, validate_chunk};
use super::wire::{
    ReceiverRecord, ResumeOffset, SenderRecord, next_sender_record, sender_protocol_error,
    write_receiver_record,
};
use super::{
    CancellationToken, ManifestEntry, ManifestEntryKind, NormalizedRelativePath, OfferedRoot,
    ProgressReporter, ReceivedTransfer, Sha256Digest, TrackingReporter, TransferBinding,
    TransferError, TransferId, TransferManifest, TransferStage, report, report_terminal,
    wire_error,
};

const HASH_BUFFER_SIZE: usize = 256 * 1024;

struct ReceiveFile {
    entry: ManifestEntry,
    destination_path: NormalizedRelativePath,
    final_path: PathBuf,
    partial_path: PathBuf,
    offset: u64,
    hasher: Sha256,
    completed: bool,
}

#[cfg(test)]
pub async fn receive_transfer<R, W>(
    expected_binding: TransferBinding,
    destination: &Path,
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<ReceivedTransfer, TransferError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    receive_transfer_checked(
        expected_binding,
        destination,
        None,
        reader,
        writer,
        cancellation,
        progress,
    )
    .await
}

pub async fn receive_offered_transfer<R, W>(
    expected_binding: TransferBinding,
    destination: &Path,
    offered: &[OfferedRoot],
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<ReceivedTransfer, TransferError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    receive_transfer_checked(
        expected_binding,
        destination,
        Some(offered),
        reader,
        writer,
        cancellation,
        progress,
    )
    .await
}

async fn receive_transfer_checked<R, W>(
    expected_binding: TransferBinding,
    destination: &Path,
    offered: Option<&[OfferedRoot]>,
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<ReceivedTransfer, TransferError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let id = expected_binding.transfer_id;
    let tracked = TrackingReporter::new(progress, 0);
    let result = receive_transfer_inner(
        expected_binding,
        destination,
        offered,
        reader,
        writer,
        cancellation,
        &tracked,
    )
    .await;
    if let Err(error) = &result
        && !error.is_retryable()
    {
        let record = match error {
            TransferError::Cancelled => ReceiverRecord::Cancelled { transfer_id: id },
            _ => ReceiverRecord::Failed {
                transfer_id: id,
                message: wire_error(error),
            },
        };
        let _ = write_receiver_record(writer, &record).await;
        let (bytes, total, path) = tracked.latest();
        report_terminal(progress, id, bytes, total, path, error);
        super::cleanup::remove_transfer_partials(destination, id, offered).await;
    }
    result
}

async fn receive_transfer_inner<R, W>(
    binding: TransferBinding,
    destination: &Path,
    offered: Option<&[OfferedRoot]>,
    reader: &mut R,
    writer: &mut W,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<ReceivedTransfer, TransferError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let id = binding.transfer_id;
    let manifest = match next_sender_record(reader, cancellation).await? {
        SenderRecord::Manifest {
            transfer_id,
            manifest,
        } if transfer_id == id && manifest.transfer_id == id => manifest,
        record => return sender_protocol_error(id, record),
    };
    manifest.validate()?;
    if let Some(offered) = offered {
        super::manifest::validate_offered_roots(&manifest, offered)?;
    }
    let destinations = super::destination::DestinationRoots::new(offered)?;
    report(
        progress,
        id,
        TransferStage::Preparing,
        0,
        manifest.total_bytes,
        None,
    );
    prepare_destination_root(destination).await?;
    let mut files = prepare_receive_files(
        destination,
        &manifest,
        &destinations,
        cancellation,
        progress,
        id,
    )
    .await?;
    let offsets = files
        .iter()
        .map(|file| ResumeOffset {
            path: file.entry.path.clone(),
            offset: file.offset,
        })
        .collect::<Vec<_>>();
    let mut transferred = offsets.iter().try_fold(0_u64, |total, offset| {
        total
            .checked_add(offset.offset)
            .ok_or_else(|| TransferError::InvalidManifest("resume byte count overflow".to_owned()))
    })?;
    let remaining = manifest
        .total_bytes
        .checked_sub(transferred)
        .ok_or_else(|| {
            TransferError::InvalidManifest("resume bytes exceed manifest total".to_owned())
        })?;
    super::space::ensure_available(destination, remaining)?;
    write_receiver_record(
        writer,
        &ReceiverRecord::Accepted {
            transfer_id: id,
            offsets,
        },
    )
    .await?;
    report(
        progress,
        id,
        TransferStage::Transferring,
        transferred,
        manifest.total_bytes,
        None,
    );
    for file in &mut files {
        let start = match next_sender_record(reader, cancellation).await? {
            SenderRecord::FileStart {
                transfer_id,
                path,
                offset,
            } if transfer_id == id && path == file.entry.path && offset == file.offset => offset,
            record => return sender_protocol_error(id, record),
        };
        let mut output = open_partial(destination, file, start).await?;
        let mut position = start;
        while position < file.entry.size {
            match next_sender_record(reader, cancellation).await? {
                SenderRecord::Chunk {
                    transfer_id,
                    path,
                    offset,
                    data,
                } if transfer_id == id && path == file.entry.path && offset == position => {
                    validate_chunk(position, file.entry.size, &data)?;
                    cancellation.check()?;
                    let output = output.as_mut().ok_or_else(|| {
                        TransferError::Protocol("received data for completed file".to_owned())
                    })?;
                    output.write_all(&data).await?;
                    file.hasher.update(&data);
                    position += data.len() as u64;
                    transferred += data.len() as u64;
                    write_receiver_record(
                        writer,
                        &ReceiverRecord::ChunkAccepted {
                            transfer_id: id,
                            path: file.entry.path.clone(),
                            next_offset: position,
                        },
                    )
                    .await?;
                    report(
                        progress,
                        id,
                        TransferStage::Transferring,
                        transferred,
                        manifest.total_bytes,
                        Some(file.entry.path.clone()),
                    );
                }
                record => return sender_protocol_error(id, record),
            }
        }
        let expected = file
            .entry
            .sha256
            .ok_or_else(|| TransferError::InvalidManifest("file checksum is missing".to_owned()))?;
        match next_sender_record(reader, cancellation).await? {
            SenderRecord::FileEnd {
                transfer_id,
                path,
                sha256,
            } if transfer_id == id && path == file.entry.path && sha256 == expected => {}
            record => return sender_protocol_error(id, record),
        }
        let actual: Sha256Digest = file.hasher.clone().finalize().into();
        if actual != expected {
            drop(output);
            remove_partial(&file.partial_path).await;
            return Err(TransferError::ChecksumMismatch(file.entry.path.clone()));
        }
        finalize_file(destination, file, output).await?;
        write_receiver_record(
            writer,
            &ReceiverRecord::FileCompleted {
                transfer_id: id,
                path: file.entry.path.clone(),
            },
        )
        .await?;
    }
    match next_sender_record(reader, cancellation).await? {
        SenderRecord::Complete { transfer_id } if transfer_id == id => {}
        record => return sender_protocol_error(id, record),
    }
    write_receiver_record(writer, &ReceiverRecord::Completed { transfer_id: id }).await?;
    report(
        progress,
        id,
        TransferStage::Completed,
        manifest.total_bytes,
        manifest.total_bytes,
        None,
    );
    Ok(ReceivedTransfer {
        binding,
        manifest,
        destination: destination.to_path_buf(),
    })
}

async fn open_partial(
    destination: &Path,
    file: &ReceiveFile,
    offset: u64,
) -> Result<Option<File>, TransferError> {
    if file.completed {
        return Ok(None);
    }
    ensure_parent_tree(destination, &file.destination_path).await?;
    validate_partial(&file.partial_path, offset).await?;
    Ok(Some(
        OpenOptions::new()
            .create(true)
            .write(true)
            .append(offset > 0)
            .truncate(offset == 0)
            .open(&file.partial_path)
            .await?,
    ))
}

async fn finalize_file(
    destination: &Path,
    file: &ReceiveFile,
    output: Option<File>,
) -> Result<(), TransferError> {
    let Some(mut output) = output else {
        return Ok(());
    };
    output.flush().await?;
    output.sync_all().await?;
    drop(output);
    ensure_parent_tree(destination, &file.destination_path).await?;
    if metadata_if_exists(&file.final_path).await?.is_some() {
        return Err(TransferError::DestinationExists(file.final_path.clone()));
    }
    fs::rename(&file.partial_path, &file.final_path).await?;
    Ok(())
}

async fn prepare_receive_files(
    destination: &Path,
    manifest: &TransferManifest,
    destinations: &super::destination::DestinationRoots,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
    id: TransferId,
) -> Result<Vec<ReceiveFile>, TransferError> {
    let mut files = Vec::new();
    let mut prepared_bytes = 0_u64;
    for entry in &manifest.entries {
        cancellation.check()?;
        let destination_path = destinations.resolve(&entry.path)?;
        let final_path = destination_path.join_to(destination);
        if entry.kind == ManifestEntryKind::Directory {
            ensure_directory(&final_path).await?;
            continue;
        }
        ensure_parent_tree(destination, &destination_path).await?;
        let partial_path = partial_path(&final_path, id, &entry.path)?;
        let expected = entry
            .sha256
            .ok_or_else(|| TransferError::InvalidManifest("file checksum is missing".to_owned()))?;
        if let Some(metadata) = metadata_if_exists(&final_path).await? {
            validate_regular_destination(&final_path, &metadata, entry.size)?;
            let (actual, hasher) = hash_existing(
                &final_path,
                entry.size,
                entry,
                cancellation,
                progress,
                id,
                &mut prepared_bytes,
                manifest.total_bytes,
            )
            .await?;
            if actual != expected {
                return Err(TransferError::DestinationExists(final_path));
            }
            files.push(ReceiveFile {
                entry: entry.clone(),
                destination_path,
                final_path,
                partial_path,
                offset: entry.size,
                hasher,
                completed: true,
            });
            continue;
        }
        let (offset, hasher) = prepare_partial(
            &partial_path,
            entry,
            expected,
            cancellation,
            progress,
            id,
            &mut prepared_bytes,
            manifest.total_bytes,
        )
        .await?;
        files.push(ReceiveFile {
            entry: entry.clone(),
            destination_path,
            final_path,
            partial_path,
            offset,
            hasher,
            completed: false,
        });
    }
    Ok(files)
}

#[allow(clippy::too_many_arguments)]
async fn prepare_partial(
    path: &Path,
    entry: &ManifestEntry,
    expected: Sha256Digest,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
    id: TransferId,
    prepared_bytes: &mut u64,
    total_bytes: u64,
) -> Result<(u64, Sha256), TransferError> {
    let Some(metadata) = metadata_if_exists(path).await? else {
        return Ok((0, Sha256::new()));
    };
    if metadata.file_type().is_symlink() {
        return Err(TransferError::Symlink(path.to_path_buf()));
    }
    if !metadata.is_file() {
        return Err(TransferError::DestinationExists(path.to_path_buf()));
    }
    if metadata.len() > entry.size {
        remove_partial(path).await;
        return Ok((0, Sha256::new()));
    }
    let offset = metadata.len();
    let (actual, hasher) = hash_existing(
        path,
        offset,
        entry,
        cancellation,
        progress,
        id,
        prepared_bytes,
        total_bytes,
    )
    .await?;
    if offset == entry.size && actual != expected {
        remove_partial(path).await;
        Ok((0, Sha256::new()))
    } else {
        Ok((offset, hasher))
    }
}

#[allow(clippy::too_many_arguments)]
async fn hash_existing(
    path: &Path,
    size: u64,
    entry: &ManifestEntry,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
    id: TransferId,
    prepared_bytes: &mut u64,
    total_bytes: u64,
) -> Result<(Sha256Digest, Sha256), TransferError> {
    let mut file = File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut remaining = size;
    let mut buffer = vec![0_u8; HASH_BUFFER_SIZE];
    while remaining > 0 {
        cancellation.check()?;
        let limit = remaining.min(buffer.len() as u64) as usize;
        let count = file.read(&mut buffer[..limit]).await?;
        if count == 0 {
            return Err(TransferError::SourceChanged(path.to_path_buf()));
        }
        hasher.update(&buffer[..count]);
        remaining -= count as u64;
        *prepared_bytes += count as u64;
        report(
            progress,
            id,
            TransferStage::Preparing,
            *prepared_bytes,
            total_bytes,
            Some(entry.path.clone()),
        );
    }
    let metadata = fs::symlink_metadata(path).await?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() != size {
        return Err(TransferError::SourceChanged(path.to_path_buf()));
    }
    Ok((hasher.clone().finalize().into(), hasher))
}

async fn prepare_destination_root(destination: &Path) -> Result<(), TransferError> {
    match metadata_if_exists(destination).await? {
        Some(metadata) if metadata.file_type().is_symlink() => {
            Err(TransferError::Symlink(destination.to_path_buf()))
        }
        Some(metadata) if !metadata.is_dir() => {
            Err(TransferError::DestinationExists(destination.to_path_buf()))
        }
        Some(_) => Ok(()),
        None => {
            fs::create_dir_all(destination).await?;
            let metadata = fs::symlink_metadata(destination).await?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                Err(TransferError::Symlink(destination.to_path_buf()))
            } else {
                Ok(())
            }
        }
    }
}

async fn ensure_parent_tree(
    destination: &Path,
    relative: &NormalizedRelativePath,
) -> Result<(), TransferError> {
    let mut current = destination.to_path_buf();
    let components = relative.as_str().split('/').collect::<Vec<_>>();
    for component in components.iter().take(components.len().saturating_sub(1)) {
        current.push(component);
        ensure_directory(&current).await?;
    }
    Ok(())
}

async fn ensure_directory(path: &Path) -> Result<(), TransferError> {
    match metadata_if_exists(path).await? {
        Some(metadata) if metadata.file_type().is_symlink() => {
            Err(TransferError::Symlink(path.to_path_buf()))
        }
        Some(metadata) if !metadata.is_dir() => {
            Err(TransferError::DestinationExists(path.to_path_buf()))
        }
        Some(_) => Ok(()),
        None => {
            fs::create_dir(path).await?;
            Ok(())
        }
    }
}

fn validate_regular_destination(
    path: &Path,
    metadata: &std::fs::Metadata,
    size: u64,
) -> Result<(), TransferError> {
    if metadata.file_type().is_symlink() {
        Err(TransferError::Symlink(path.to_path_buf()))
    } else if !metadata.is_file() || metadata.len() != size {
        Err(TransferError::DestinationExists(path.to_path_buf()))
    } else {
        Ok(())
    }
}

async fn validate_partial(path: &Path, size: u64) -> Result<(), TransferError> {
    match metadata_if_exists(path).await? {
        Some(metadata) if metadata.file_type().is_symlink() => {
            Err(TransferError::Symlink(path.to_path_buf()))
        }
        Some(metadata) if metadata.is_file() && metadata.len() == size => Ok(()),
        Some(_) => Err(TransferError::Protocol(
            "partial file changed after resume negotiation".to_owned(),
        )),
        None if size == 0 => Ok(()),
        None => Err(TransferError::Protocol(
            "partial file disappeared after resume negotiation".to_owned(),
        )),
    }
}

async fn metadata_if_exists(path: &Path) -> Result<Option<std::fs::Metadata>, TransferError> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn remove_partial(path: &Path) {
    if let Ok(Some(metadata)) = metadata_if_exists(path).await
        && metadata.is_file()
        && !metadata.file_type().is_symlink()
    {
        let _ = fs::remove_file(path).await;
    }
}
