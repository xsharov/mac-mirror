use std::sync::Mutex;

use sha2::{Digest, Sha256};
use tempfile::tempdir;
use tokio::io::{duplex, split};

use super::*;

async fn receive_manifest_with_offer(
    entries: Vec<ManifestEntry>,
    total_bytes: u64,
    offered: Vec<OfferedRoot>,
) -> Result<ReceivedTransfer, TransferError> {
    let destination = tempdir().unwrap();
    let binding = TransferBinding::random(123);
    let manifest = TransferManifest {
        version: FILE_TRANSFER_VERSION,
        transfer_id: binding.transfer_id,
        entries,
        total_bytes,
    };
    let (sender, receiver) = duplex(64 * 1024);
    let (_sender_read, mut sender_write) = split(sender);
    let (mut receiver_read, mut receiver_write) = split(receiver);
    write_sender_record(
        &mut sender_write,
        &SenderRecord::Manifest {
            transfer_id: binding.transfer_id,
            manifest,
        },
    )
    .await
    .unwrap();
    let cancellation = CancellationToken::default();
    receive_offered_transfer(
        binding,
        destination.path(),
        &offered,
        &mut receiver_read,
        &mut receiver_write,
        &cancellation,
        &|_| {},
    )
    .await
}

async fn run_prepared_with_offer(
    prepared: &PreparedTransfer,
    binding: TransferBinding,
    destination: &std::path::Path,
    offered: &[OfferedRoot],
) -> (
    Result<TransferManifest, TransferError>,
    Result<ReceivedTransfer, TransferError>,
) {
    let (sender, receiver) = duplex(64 * 1024);
    let (mut sender_read, mut sender_write) = split(sender);
    let (mut receiver_read, mut receiver_write) = split(receiver);
    let sender_cancel = CancellationToken::default();
    let receiver_cancel = CancellationToken::default();
    let silent = |_event| {};
    tokio::join!(
        send_prepared(
            prepared,
            &mut sender_read,
            &mut sender_write,
            &sender_cancel,
            &silent,
        ),
        receive_offered_transfer(
            binding,
            destination,
            offered,
            &mut receiver_read,
            &mut receiver_write,
            &receiver_cancel,
            &silent,
        )
    )
}

#[test]
fn rejects_path_traversal_and_unsafe_cross_platform_names() {
    for path in [
        "../secret",
        "/absolute",
        "folder//file",
        "folder/./file",
        "folder/../file",
        "C:/file",
        "folder\\file",
        "CON",
        "file. ",
    ] {
        assert!(NormalizedRelativePath::parse(path).is_err(), "{path}");
    }
    assert!(NormalizedRelativePath::parse("folder/nested/file.bin").is_ok());
}

#[tokio::test]
async fn offered_transfer_rejects_an_extra_implicit_root() {
    let empty_digest = Sha256::digest([]).into();
    let result = receive_manifest_with_offer(
        vec![
            ManifestEntry {
                path: NormalizedRelativePath::parse("allowed").unwrap(),
                kind: ManifestEntryKind::Directory,
                size: 0,
                sha256: None,
            },
            ManifestEntry {
                path: NormalizedRelativePath::parse("extra/secret.bin").unwrap(),
                kind: ManifestEntryKind::File,
                size: 0,
                sha256: Some(empty_digest),
            },
        ],
        0,
        vec![OfferedRoot {
            name: "allowed".to_owned(),
            is_directory: true,
            size: None,
        }],
    )
    .await;
    assert!(matches!(
        result,
        Err(TransferError::InvalidManifest(message))
            if message.contains("outside the accepted roots")
    ));
}

#[tokio::test]
async fn offered_transfer_rejects_mismatched_root_type_and_size() {
    let entry = ManifestEntry {
        path: NormalizedRelativePath::parse("data.bin").unwrap(),
        kind: ManifestEntryKind::File,
        size: 3,
        sha256: Some(Sha256::digest(b"abc").into()),
    };
    for offered in [
        OfferedRoot {
            name: "data.bin".to_owned(),
            is_directory: true,
            size: None,
        },
        OfferedRoot {
            name: "data.bin".to_owned(),
            is_directory: false,
            size: Some(4),
        },
    ] {
        let result = receive_manifest_with_offer(vec![entry.clone()], 3, vec![offered]).await;
        assert!(matches!(
            result,
            Err(TransferError::InvalidManifest(message))
                if message.contains("does not match the offer")
        ));
    }
}

#[tokio::test]
async fn offered_transfer_accepts_a_valid_nested_directory() {
    let source = tempdir().unwrap();
    let destination = tempdir().unwrap();
    let root = source.path().join("payload");
    std::fs::create_dir_all(root.join("one/two/empty")).unwrap();
    std::fs::write(root.join("one/two/data.bin"), b"nested data").unwrap();
    let binding = TransferBinding::random(124);
    let prepared = prepare_transfer(
        binding.clone(),
        &[root],
        &CancellationToken::default(),
        &|_| {},
    )
    .await
    .unwrap();
    let offered = [OfferedRoot {
        name: "payload".to_owned(),
        is_directory: true,
        size: None,
    }];
    let (sent, received) =
        run_prepared_with_offer(&prepared, binding, destination.path(), &offered).await;
    sent.unwrap();
    received.unwrap();
    assert_eq!(
        std::fs::read(destination.path().join("payload/one/two/data.bin")).unwrap(),
        b"nested data"
    );
    assert!(destination.path().join("payload/one/two/empty").is_dir());
}

#[tokio::test(start_paused = true)]
async fn inactive_wire_read_times_out_without_wall_clock_delay() {
    let (mut reader, _idle_peer) = duplex(64);
    let cancellation = CancellationToken::default();
    let result = super::wire::next_sender_record(&mut reader, &cancellation).await;
    assert!(matches!(
        result,
        Err(TransferError::NetworkTimeout("wire read"))
    ));
}

#[tokio::test]
async fn duplicate_root_names_are_renamed_deterministically() {
    let source = tempdir().unwrap();
    let first = source.path().join("first");
    let second = source.path().join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let first_file = first.join("same.bin");
    let second_file = second.join("same.bin");
    std::fs::write(&first_file, b"first").unwrap();
    std::fs::write(&second_file, b"second").unwrap();
    let prepared = prepare_transfer(
        TransferBinding::random(1),
        &[first_file, second_file],
        &CancellationToken::default(),
        &|_| {},
    )
    .await
    .unwrap();
    let roots = prepared
        .root_paths()
        .iter()
        .map(NormalizedRelativePath::as_str)
        .collect::<Vec<_>>();
    assert_eq!(roots, ["same.bin", "same (2).bin"]);
}

#[tokio::test]
async fn transfers_nested_folders_and_binary_files() {
    let source = tempdir().unwrap();
    let destination = tempdir().unwrap();
    let root = source.path().join("payload");
    std::fs::create_dir_all(root.join("nested/empty")).unwrap();
    let binary = (0..(MAX_CHUNK_SIZE + 197))
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    std::fs::write(root.join("nested/data.bin"), &binary).unwrap();
    std::fs::write(root.join("note.txt"), b"hello").unwrap();
    let binding = TransferBinding::random(42);
    let events = Mutex::new(Vec::new());
    let reporter = |event: TransferProgress| events.lock().unwrap().push(event);
    let prepared = prepare_transfer(
        binding.clone(),
        &[root],
        &CancellationToken::default(),
        &reporter,
    )
    .await
    .unwrap();
    let (left, right) = duplex(64 * 1024);
    let (mut sender_read, mut sender_write) = split(left);
    let (mut receiver_read, mut receiver_write) = split(right);
    let silent = |_event| {};
    let sender_cancel = CancellationToken::default();
    let receiver_cancel = CancellationToken::default();
    let (sent, received) = tokio::join!(
        send_prepared(
            &prepared,
            &mut sender_read,
            &mut sender_write,
            &sender_cancel,
            &silent,
        ),
        receive_transfer(
            binding,
            destination.path(),
            &mut receiver_read,
            &mut receiver_write,
            &receiver_cancel,
            &silent,
        )
    );
    assert_eq!(sent.unwrap(), received.unwrap().manifest);
    assert_eq!(
        std::fs::read(destination.path().join("payload/nested/data.bin")).unwrap(),
        binary
    );
    assert_eq!(
        std::fs::read(destination.path().join("payload/note.txt")).unwrap(),
        b"hello"
    );
    assert!(destination.path().join("payload/nested/empty").is_dir());
}

#[tokio::test]
async fn detects_integrity_failure_when_source_changes() {
    let source = tempdir().unwrap();
    let destination = tempdir().unwrap();
    let file = source.path().join("data.bin");
    std::fs::write(&file, vec![1_u8; 4096]).unwrap();
    let binding = TransferBinding::random(7);
    let silent = |_event| {};
    let prepared = prepare_transfer(
        binding.clone(),
        std::slice::from_ref(&file),
        &CancellationToken::default(),
        &silent,
    )
    .await
    .unwrap();
    std::fs::write(&file, vec![2_u8; 4096]).unwrap();
    let (left, right) = duplex(64 * 1024);
    let (mut sender_read, mut sender_write) = split(left);
    let (mut receiver_read, mut receiver_write) = split(right);
    let sender_cancel = CancellationToken::default();
    let receiver_cancel = CancellationToken::default();
    let (sent, received) = tokio::join!(
        send_prepared(
            &prepared,
            &mut sender_read,
            &mut sender_write,
            &sender_cancel,
            &silent,
        ),
        receive_transfer(
            binding,
            destination.path(),
            &mut receiver_read,
            &mut receiver_write,
            &receiver_cancel,
            &silent,
        )
    );
    assert!(matches!(received, Err(TransferError::ChecksumMismatch(_))));
    assert!(matches!(sent, Err(TransferError::RemoteFailed(_))));
    assert!(!destination.path().join("data.bin").exists());
    assert!(
        std::fs::read_dir(destination.path())
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".partial"))
    );
}

#[tokio::test]
async fn cancellation_removes_partial_files() {
    let source = tempdir().unwrap();
    let destination = tempdir().unwrap();
    let file = source.path().join("large.bin");
    let contents = vec![9_u8; MAX_CHUNK_SIZE * 3 + 31];
    std::fs::write(&file, &contents).unwrap();
    let binding = TransferBinding::random(99);
    let silent = |_event| {};
    let prepared = prepare_transfer(
        binding.clone(),
        &[file],
        &CancellationToken::default(),
        &silent,
    )
    .await
    .unwrap();
    let (left, right) = duplex(64 * 1024);
    let (mut sender_read, mut sender_write) = split(left);
    let (mut receiver_read, mut receiver_write) = split(right);
    let sender_cancel = CancellationToken::default();
    let cancel_from_progress = sender_cancel.clone();
    let sender_reporter = move |event: TransferProgress| {
        if event.stage == TransferStage::Transferring
            && event.bytes_transferred >= MAX_CHUNK_SIZE as u64
        {
            cancel_from_progress.cancel();
        }
    };
    let receiver_cancel = CancellationToken::default();
    let (sent, received) = tokio::join!(
        send_prepared(
            &prepared,
            &mut sender_read,
            &mut sender_write,
            &sender_cancel,
            &sender_reporter,
        ),
        receive_transfer(
            binding.clone(),
            destination.path(),
            &mut receiver_read,
            &mut receiver_write,
            &receiver_cancel,
            &silent,
        )
    );
    assert!(matches!(sent, Err(TransferError::Cancelled)));
    assert!(matches!(received, Err(TransferError::Cancelled)));
    assert!(!destination.path().join("large.bin").exists());
    let partial = std::fs::read_dir(destination.path())
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".partial"));
    assert!(partial.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_source_symlinks() {
    use std::os::unix::fs::symlink;

    let source = tempdir().unwrap();
    let target = source.path().join("target.bin");
    let link = source.path().join("link.bin");
    std::fs::write(&target, b"content").unwrap();
    symlink(&target, &link).unwrap();
    let result = prepare_transfer(
        TransferBinding::random(1),
        &[link],
        &CancellationToken::default(),
        &|_| {},
    )
    .await;
    assert!(matches!(result, Err(TransferError::Symlink(_))));
}
