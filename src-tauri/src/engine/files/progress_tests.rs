use super::*;

fn engine() -> Engine {
    Engine::unstarted(
        ConfigStore::new("unused-file-progress-test.json"),
        AppSettings::default(),
        mpsc::channel().1,
        mpsc::channel().0,
    )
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

#[tokio::test(start_paused = true)]
async fn unanswered_offers_expire_and_release_sources_but_accepted_ones_continue() {
    LocalSet::new()
        .run_until(async {
            let mut engine = engine();
            let waiting = add_transfer(&mut engine, false);
            let accepted = add_transfer(&mut engine, false);
            let transfer = engine.file_transfers.get_mut(&waiting).unwrap();
            transfer.role = ManagedFileTransferRole::Outgoing {
                paths: Some(vec![PathBuf::from("report.txt")]),
                preparing: false,
                prepared: None,
                accepted: false,
                started: false,
                attempts: 0,
            };
            transfer.snapshot.status = FileTransferStatus::Connecting;
            engine.schedule_transfer_deadline(waiting, 0, OUTGOING_OFFER_TIMEOUT);
            tokio::task::yield_now().await;
            tokio::time::advance(OUTGOING_OFFER_TIMEOUT).await;
            let timeout = engine.event_rx.recv().await.unwrap();
            engine.handle_network(timeout).await;
            let transfer = &engine.file_transfers[&waiting];
            assert_eq!(transfer.snapshot.status, FileTransferStatus::Failed);
            assert!(transfer.cancellation.is_cancelled());
            assert!(matches!(
                transfer.role,
                ManagedFileTransferRole::Outgoing {
                    paths: None,
                    prepared: None,
                    ..
                }
            ));
            engine.handle_transfer_deadline(accepted, 0);
            assert!(!engine.file_transfers[&accepted].finalized);
        })
        .await;
}

#[tokio::test]
async fn later_clipboard_changes_do_not_reschedule_cleanup_for_the_entire_history() {
    let mut engine = engine();
    let old = add_transfer(&mut engine, true);
    engine
        .file_transfers
        .get_mut(&old)
        .unwrap()
        .snapshot
        .trigger = FileTransferTrigger::Clipboard;
    engine.complete_file_transfer(old, None);
    engine.note_local_clipboard_change();
    assert_eq!(
        engine.file_transfers[&old].snapshot.status,
        FileTransferStatus::Completed
    );
    assert_eq!(engine.active_file_clipboard, None);
}
