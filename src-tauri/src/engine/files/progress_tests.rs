use super::*;

fn engine() -> Engine {
    let settings = AppSettings::default();
    let (_, command_rx) = std::sync::mpsc::channel();
    let (event_tx, event_rx) = tokio_mpsc::channel(16);
    let (monitor_tx, _) = std::sync::mpsc::channel();
    Engine {
        store: ConfigStore::new("unused-file-progress-test.json"),
        snapshot: EngineSnapshot::starting(settings.clone()),
        settings,
        command_rx,
        capture: None,
        emulation: None,
        clipboard: None,
        file_bridge: None,
        connections: HashMap::new(),
        file_transfers: HashMap::new(),
        next_file_transfer_order: 1,
        remote_clipboard_sequences: HashMap::new(),
        latest_clipboard_epoch: 0,
        clipboard_arbiter: ClipboardGenerationArbiter::default(),
        pending: HashMap::new(),
        control: None,
        receiving: None,
        capture_handles: HashMap::new(),
        next_handle: 1,
        next_sequence: 1,
        event_rx,
        event_tx,
        udp_sender: None,
        network_tasks: Vec::new(),
        monitor_tx,
        shutdown_reply: None,
        shutting_down: false,
    }
}

fn add_transfer(engine: &mut Engine, incoming: bool) -> FileTransferId {
    let binding = TransferBinding::random(19);
    let id = binding.transfer_id;
    let items = vec![FileOfferItem {
        name: "report.txt".to_owned(),
        is_directory: false,
        size: Some(4),
    }];
    let role = if incoming {
        ManagedFileTransferRole::Incoming {
            items: items.clone(),
            destination: None,
            started: true,
            attempts: 1,
            shelf_updated_at: None,
        }
    } else {
        ManagedFileTransferRole::Outgoing {
            paths: None,
            preparing: false,
            prepared: None,
            accepted: true,
            started: true,
            attempts: 1,
        }
    };
    let peer_id = DeviceId::new();
    let snapshot = engine.new_file_transfer_snapshot(
        id,
        peer_id,
        if incoming {
            FileTransferDirection::Incoming
        } else {
            FileTransferDirection::Outgoing
        },
        FileTransferTrigger::DragDrop,
        &items,
        FileTransferStatus::Transferring,
    );
    engine.file_transfers.insert(
        id,
        ManagedFileTransfer {
            binding,
            peer_id,
            snapshot,
            cancellation: CancellationToken::default(),
            clipboard_epoch: None,
            finalized: false,
            role,
            order: 1,
        },
    );
    id
}

fn completed_progress(id: FileTransferId) -> TransferProgress {
    TransferProgress {
        transfer_id: id,
        stage: TransferStage::Completed,
        bytes_transferred: 4,
        total_bytes: 4,
        current_path: None,
        message: None,
    }
}

#[tokio::test]
async fn completed_progress_waits_for_the_actual_task_result() {
    let mut engine = engine();
    let id = add_transfer(&mut engine, false);

    engine.handle_transfer_progress(completed_progress(id));
    tokio::task::yield_now().await;

    let pending = &engine.file_transfers[&id];
    assert!(!pending.finalized);
    assert_eq!(pending.snapshot.status, FileTransferStatus::Transferring);
    assert_eq!(pending.snapshot.bytes_done, 4);

    engine
        .handle_transfer_finished(id, Ok(TransferTaskResult::Sent))
        .await;

    let finished = &engine.file_transfers[&id];
    assert!(finished.finalized);
    assert_eq!(finished.snapshot.status, FileTransferStatus::Completed);
}

#[tokio::test]
async fn cancellation_after_completed_progress_wins_over_late_success() {
    let mut engine = engine();
    let id = add_transfer(&mut engine, false);
    engine.handle_transfer_progress(completed_progress(id));
    engine.file_transfers[&id].cancellation.cancel();

    engine
        .handle_transfer_finished(id, Ok(TransferTaskResult::Sent))
        .await;

    let transfer = &engine.file_transfers[&id];
    assert!(transfer.finalized);
    assert_eq!(transfer.snapshot.status, FileTransferStatus::Cancelled);
    assert!(transfer.snapshot.error.is_empty());
    engine.handle_transfer_progress(completed_progress(id));
    assert_eq!(
        engine.file_transfers[&id].snapshot.status,
        FileTransferStatus::Cancelled
    );
}

#[tokio::test]
async fn incoming_disconnect_during_completion_gap_remains_failed() {
    let mut engine = engine();
    let id = add_transfer(&mut engine, true);
    let peer_id = engine.file_transfers[&id].peer_id;
    let received = ReceivedTransfer {
        binding: engine.file_transfers[&id].binding.clone(),
        destination: file_shelf_destination(id),
        manifest: crate::file_transfer::TransferManifest {
            version: crate::file_transfer::FILE_TRANSFER_VERSION,
            transfer_id: id,
            total_bytes: 4,
            entries: vec![crate::file_transfer::ManifestEntry {
                path: NormalizedRelativePath::parse("report.txt").unwrap(),
                kind: crate::file_transfer::ManifestEntryKind::File,
                size: 4,
                sha256: Some([0; 32]),
            }],
        },
    };
    engine.handle_transfer_progress(completed_progress(id));

    engine.fail_file_transfers_for_peer(peer_id, "peer disconnected");
    engine
        .handle_transfer_finished(id, Ok(TransferTaskResult::Received(received)))
        .await;

    let transfer = &engine.file_transfers[&id];
    assert!(transfer.finalized);
    assert_eq!(transfer.snapshot.status, FileTransferStatus::Failed);
    assert_eq!(transfer.snapshot.error, "peer disconnected");
}
