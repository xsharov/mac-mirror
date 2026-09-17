impl Engine {
    fn handle_transfer_progress(&mut self, progress: TransferProgress) {
        let Some(transfer) = self.file_transfers.get_mut(&progress.transfer_id) else {
            return;
        };
        if transfer.finalized || is_terminal_status(transfer.snapshot.status) {
            return;
        }
        transfer.snapshot.status = match progress.stage {
            TransferStage::Preparing => FileTransferStatus::Preparing,
            TransferStage::Transferring => FileTransferStatus::Transferring,
            TransferStage::Completed | TransferStage::Failed | TransferStage::Cancelled => {
                transfer.snapshot.status
            }
        };
        transfer.snapshot.bytes_done = progress.bytes_transferred;
        transfer.snapshot.total_bytes = progress.total_bytes;
        transfer.snapshot.current_path = progress
            .current_path
            .map(|path| path.to_string())
            .unwrap_or_default();
        if let Some(message) = progress.message {
            transfer.snapshot.error = message;
        }
        if transfer.snapshot.trigger == FileTransferTrigger::DragDrop
            && let ManagedFileTransferRole::Incoming {
                shelf_updated_at, ..
            } = &mut transfer.role
            && shelf_updated_at.is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
            && let Some(bridge) = self.file_bridge.as_ref()
        {
            *shelf_updated_at = Some(Instant::now());
            if let Err(error) = bridge.update_file_shelf(
                &progress.transfer_id.to_string(),
                progress.bytes_transferred,
                progress.total_bytes,
            ) {
                self.notify_file_failure(progress.transfer_id, &error);
                self.fail_file_transfer(progress.transfer_id, error);
            }
        }
    }

    async fn handle_transfer_finished(
        &mut self,
        transfer_id: FileTransferId,
        result: Result<TransferTaskResult, TransferTaskError>,
    ) {
        let Some(transfer) = self.file_transfers.get(&transfer_id) else {
            return;
        };
        if transfer.finalized {
            return;
        }
        if transfer.cancellation.is_cancelled() {
            self.cancel_file_transfer_id(transfer_id, false);
            return;
        }
        match transfer.snapshot.status {
            FileTransferStatus::Cancelled => {
                self.cancel_file_transfer_id(transfer_id, false);
                return;
            }
            FileTransferStatus::Failed => {
                let error = if transfer.snapshot.error.is_empty() {
                    match &result {
                        Err(error) => error.message.clone(),
                        Ok(_) => "file transfer failed".to_owned(),
                    }
                } else {
                    transfer.snapshot.error.clone()
                };
                self.notify_file_failure(transfer_id, &error);
                self.fail_file_transfer(transfer_id, error);
                return;
            }
            _ => {}
        }
        match result {
            Ok(TransferTaskResult::Sent) => self.complete_file_transfer(transfer_id, None),
            Ok(TransferTaskResult::Received(received)) => {
                let valid_binding = self
                    .file_transfers
                    .get(&transfer_id)
                    .is_some_and(|transfer| transfer.binding == received.binding);
                if !valid_binding {
                    let error = "received transfer binding mismatch".to_owned();
                    self.notify_file_failure(transfer_id, &error);
                    self.fail_file_transfer(transfer_id, error);
                    return;
                }
                let completion = received.clone();
                self.finish_received_file_transfer(transfer_id, received)
                    .await;
                let active = self
                    .file_transfers
                    .get(&transfer_id)
                    .is_some_and(|transfer| !transfer.finalized);
                if active {
                    self.complete_file_transfer(transfer_id, Some(&completion));
                }
            }
            Err(error) => {
                if self.retry_file_transfer(transfer_id, &error) {
                    return;
                }
                self.notify_file_failure(transfer_id, &error.message);
                self.fail_file_transfer(transfer_id, error.message);
            }
        }
    }

    async fn accept_incoming_file_transfer(
        &mut self,
        transfer_id: FileTransferId,
        destination: PathBuf,
    ) {
        let accepted = self
            .file_transfers
            .get_mut(&transfer_id)
            .and_then(|transfer| {
                if transfer.finalized || is_terminal_status(transfer.snapshot.status) {
                    return None;
                }
                let ManagedFileTransferRole::Incoming {
                    destination: slot,
                    started,
                    attempts,
                    ..
                } = &mut transfer.role
                else {
                    return None;
                };
                let expected_status = FileTransferStatus::Connecting;
                if *started || slot.is_some() || transfer.snapshot.status != expected_status {
                    return None;
                }
                *slot = Some(destination.clone());
                transfer.snapshot.destination = destination.display().to_string();
                transfer.snapshot.status = FileTransferStatus::Connecting;
                Some((transfer.peer_id, transfer.binding.session_id, *attempts))
            });
        if let Some((peer_id, session_id, generation)) = accepted {
            self.send_control(
                peer_id,
                WireMessage::FileAccept {
                    session_id,
                    transfer_id,
                },
            );
            self.schedule_incoming_transfer_deadline(transfer_id, generation);
        }
    }

    fn cancel_file_transfer(&mut self, transfer_id: &str) -> Result<(), String> {
        let id = self
            .file_transfer_id(transfer_id)
            .ok_or_else(|| "file transfer not found".to_owned())?;
        self.cancel_file_transfer_id(id, true);
        Ok(())
    }

    fn cancel_remote_file_transfer(&mut self, peer_id: DeviceId, transfer_id: FileTransferId) {
        let owned = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                transfer.peer_id == peer_id && !is_terminal_status(transfer.snapshot.status)
            });
        if owned {
            self.cancel_file_transfer_id(transfer_id, false);
        }
    }

    fn fail_remote_file_transfer(
        &mut self,
        peer_id: DeviceId,
        transfer_id: FileTransferId,
        reason: String,
    ) {
        let owned = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                transfer.peer_id == peer_id && !is_terminal_status(transfer.snapshot.status)
            });
        if owned {
            self.fail_file_transfer(transfer_id, bounded_transfer_reason(reason));
        }
    }

    fn cancel_file_transfer_id(&mut self, transfer_id: FileTransferId, notify: bool) {
        if self
            .file_transfers
            .get(&transfer_id)
            .is_none_or(|transfer| {
                transfer.finalized
                    || matches!(
                        transfer.snapshot.status,
                        FileTransferStatus::Completed | FileTransferStatus::Failed
                    )
            })
        {
            return;
        }
        let details = self.file_transfers.get_mut(&transfer_id).map(|transfer| {
            let cleanup = match &transfer.role {
                ManagedFileTransferRole::Incoming {
                    items,
                    destination: Some(destination),
                    ..
                } => Some((destination.clone(), offered_receive_roots(items))),
                _ => None,
            };
            transfer.cancellation.cancel();
            transfer.finalized = true;
            transfer.snapshot.status = FileTransferStatus::Cancelled;
            transfer.snapshot.error.clear();
            (
                transfer.peer_id,
                transfer.binding.session_id,
                transfer.snapshot.trigger,
                transfer.snapshot.direction,
                cleanup,
            )
        });
        if let Some((peer_id, session_id, trigger, direction, cleanup)) = details {
            if notify {
                self.send_control(
                    peer_id,
                    WireMessage::FileCancel {
                        session_id,
                        transfer_id,
                    },
                );
            }
            if trigger == FileTransferTrigger::DragDrop
                && direction == FileTransferDirection::Incoming
                && let Some(bridge) = self.file_bridge.as_ref()
            {
                let _ = bridge.fail_file_shelf(&transfer_id.to_string(), "Transfer cancelled");
            }
            self.clear_deferred_file_paste(transfer_id);
            if direction == FileTransferDirection::Incoming
                && trigger == FileTransferTrigger::Clipboard
            {
                self.schedule_file_clipboard_cleanup(transfer_id);
            }
            if let Some((destination, items)) = cleanup {
                schedule_partial_cleanup(destination, transfer_id, items);
            }
        }
    }

    fn fail_file_transfer(&mut self, transfer_id: FileTransferId, error: String) {
        let active = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                !transfer.finalized && transfer.snapshot.status != FileTransferStatus::Cancelled
            });
        if !active {
            return;
        }
        let drag = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                transfer.snapshot.trigger == FileTransferTrigger::DragDrop
                    && transfer.snapshot.direction == FileTransferDirection::Incoming
            });
        let clipboard = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| {
                transfer.snapshot.direction == FileTransferDirection::Incoming
                    && transfer.snapshot.trigger == FileTransferTrigger::Clipboard
            });
        let cleanup =
            self.file_transfers
                .get(&transfer_id)
                .and_then(|transfer| match &transfer.role {
                    ManagedFileTransferRole::Incoming {
                        items,
                        destination: Some(destination),
                        ..
                    } => Some((destination.clone(), offered_receive_roots(items))),
                    _ => None,
                });
        if let Some(transfer) = self.file_transfers.get_mut(&transfer_id) {
            transfer.cancellation.cancel();
            transfer.finalized = true;
            if transfer.snapshot.status != FileTransferStatus::Cancelled {
                transfer.snapshot.status = FileTransferStatus::Failed;
                transfer.snapshot.error = error.clone();
            }
        }
        if drag && let Some(bridge) = self.file_bridge.as_ref() {
            let _ = bridge.fail_file_shelf(&transfer_id.to_string(), &error);
        }
        self.clear_deferred_file_paste(transfer_id);
        if clipboard {
            self.schedule_file_clipboard_cleanup(transfer_id);
        }
        if let Some((destination, items)) = cleanup {
            schedule_partial_cleanup(destination, transfer_id, items);
        }
    }

    fn fail_file_transfers_for_peer(&mut self, peer_id: DeviceId, reason: &str) {
        let ids = self
            .file_transfers
            .iter()
            .filter(|(_, transfer)| {
                transfer.peer_id == peer_id && !is_terminal_status(transfer.snapshot.status)
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in ids {
            self.fail_file_transfer(id, reason.to_owned());
        }
    }

    fn complete_file_transfer(
        &mut self,
        transfer_id: FileTransferId,
        received: Option<&ReceivedTransfer>,
    ) {
        let mut clipboard = false;
        if let Some(transfer) = self.file_transfers.get_mut(&transfer_id) {
            if transfer.finalized
                || matches!(
                    transfer.snapshot.status,
                    FileTransferStatus::Failed | FileTransferStatus::Cancelled
                )
            {
                return;
            }
            transfer.finalized = true;
            clipboard = transfer.snapshot.direction == FileTransferDirection::Incoming
                && transfer.snapshot.trigger == FileTransferTrigger::Clipboard;
            transfer.snapshot.status = FileTransferStatus::Completed;
            transfer.snapshot.error.clear();
            transfer.snapshot.current_path.clear();
            if let Some(received) = received {
                transfer.snapshot.bytes_done = received.manifest.total_bytes;
                transfer.snapshot.total_bytes = received.manifest.total_bytes;
                transfer.snapshot.destination = received.destination.display().to_string();
            } else {
                transfer.snapshot.bytes_done = transfer.snapshot.total_bytes;
            }
        }
        if clipboard {
            self.schedule_file_clipboard_cleanup(transfer_id);
        }
    }

    async fn finish_received_file_transfer(
        &mut self,
        transfer_id: FileTransferId,
        received: ReceivedTransfer,
    ) {
        let Some(transfer) = self.file_transfers.get(&transfer_id) else {
            return;
        };
        let trigger = transfer.snapshot.trigger;
        let clipboard_epoch = transfer.clipboard_epoch;
        match trigger {
            FileTransferTrigger::Clipboard => {
                if clipboard_epoch != Some(self.latest_clipboard_epoch) {
                    self.schedule_file_clipboard_cleanup(transfer_id);
                    return;
                }
                let paths = received
                    .manifest
                    .entries
                    .iter()
                    .filter(|entry| !entry.path.as_str().contains('/'))
                    .map(|entry| entry.path.join_to(&received.destination))
                    .collect::<Vec<_>>();
                let result = self
                    .file_bridge
                    .as_mut()
                    .ok_or_else(|| "file clipboard bridge is unavailable".to_owned())
                    .and_then(|bridge| bridge.set_clipboard_paths(&paths));
                if let Err(error) = result {
                    self.fail_file_transfer(transfer_id, error);
                } else {
                    self.complete_deferred_file_paste(transfer_id);
                }
            }
            FileTransferTrigger::DragDrop => {
                let result = match &transfer.role {
                    ManagedFileTransferRole::Incoming { items, .. } => {
                        shelf_received_paths(&received, items)
                    }
                    _ => Err("received shelf transfer is not incoming".to_owned()),
                }
                .and_then(|paths| {
                    self.file_bridge
                        .as_ref()
                        .ok_or_else(|| "incoming file window is unavailable".to_owned())?
                        .complete_file_shelf(&transfer_id.to_string(), &paths)
                });
                if let Err(error) = result {
                    self.fail_file_transfer(transfer_id, error);
                }
            }
        }
    }
    fn reject_file_offer(&self, peer_id: DeviceId, binding: &TransferBinding, reason: &str) {
        self.send_control(
            peer_id,
            WireMessage::FileReject {
                session_id: binding.session_id,
                transfer_id: binding.transfer_id,
                reason: bounded_transfer_reason(reason.to_owned()),
            },
        );
    }

    fn notify_file_failure(&self, transfer_id: FileTransferId, reason: &str) {
        let Some(transfer) = self.file_transfers.get(&transfer_id) else {
            return;
        };
        self.send_control(
            transfer.peer_id,
            WireMessage::FileFailed {
                session_id: transfer.binding.session_id,
                transfer_id,
                reason: bounded_transfer_reason(reason.to_owned()),
            },
        );
    }
}
