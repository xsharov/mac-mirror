impl Engine {
    fn handle_transfer_progress(&mut self, progress: TransferProgress) {
        let Some(transfer) = self.file_transfers.get_mut(&progress.transfer_id) else {
            return;
        };
        if is_terminal_status(transfer.snapshot.status) {
            return;
        }
        transfer.snapshot.status = match progress.stage {
            TransferStage::Preparing => FileTransferStatus::Preparing,
            TransferStage::Transferring => FileTransferStatus::Transferring,
            TransferStage::Completed => FileTransferStatus::Completed,
            TransferStage::Failed => FileTransferStatus::Failed,
            TransferStage::Cancelled => FileTransferStatus::Cancelled,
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
                self.finish_received_file_transfer(transfer_id, received).await;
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

    async fn handle_remote_file_drop(
        &mut self,
        transfer_id: &str,
        destinations: Vec<PromiseDestination>,
    ) {
        let Some(id) = self.file_transfer_id(transfer_id) else {
            return;
        };
        let active = self.file_transfers.get(&id).is_some_and(|transfer| {
            transfer.snapshot.direction == FileTransferDirection::Incoming
                && transfer.snapshot.trigger == FileTransferTrigger::DragDrop
                && matches!(
                    transfer.role,
                    ManagedFileTransferRole::Incoming { started, .. }
                        if incoming_drop_is_allowed(
                            transfer.finalized,
                            transfer.snapshot.status,
                            started,
                        )
                )
        });
        if !active {
            return;
        }
        let destination = self.file_transfers.get_mut(&id).and_then(|transfer| {
            let ManagedFileTransferRole::Incoming {
                items,
                promises,
                ..
            } = &mut transfer.role
            else {
                return None;
            };
            if destinations.len() != items.len()
                || destinations
                    .iter()
                    .zip(items.iter())
                    .any(|(destination, item)| {
                        destination.destination_path.file_name().and_then(|name| name.to_str())
                            != Some(item.name.as_str())
                    })
            {
                return None;
            }
            let parent = destinations.first()?.destination_path.parent()?.to_path_buf();
            if destinations
                .iter()
                .any(|destination| destination.destination_path.parent() != Some(parent.as_path()))
            {
                return None;
            }
            *promises = destinations;
            Some(parent)
        });
        match destination {
            Some(destination) => self.accept_incoming_file_transfer(id, destination).await,
            None => {
                let error = "Finder returned inconsistent drop destinations".to_owned();
                self.notify_file_failure(id, &error);
                self.fail_file_transfer(id, error);
            }
        }
    }

    async fn accept_incoming_file_transfer(
        &mut self,
        transfer_id: FileTransferId,
        destination: PathBuf,
    ) {
        let accepted = self.file_transfers.get_mut(&transfer_id).and_then(|transfer| {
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
            let expected_status = match transfer.snapshot.trigger {
                FileTransferTrigger::Clipboard => FileTransferStatus::Connecting,
                FileTransferTrigger::DragDrop => FileTransferStatus::WaitingForDrop,
            };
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

    fn cancel_remote_file_transfer(
        &mut self,
        peer_id: DeviceId,
        transfer_id: FileTransferId,
    ) {
        let owned = self.file_transfers.get(&transfer_id).is_some_and(|transfer| {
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
        let owned = self.file_transfers.get(&transfer_id).is_some_and(|transfer| {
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
                } => Some((destination.clone(), items.clone())),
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
            if let Some(bridge) = self.file_bridge.as_ref() {
                let _ = bridge.cancel_drag_release_latch(&transfer_id.to_string());
            }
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
                && let Some(bridge) = self.file_bridge.as_ref()
            {
                bridge.cancel_drag(&transfer_id.to_string(), "transfer cancelled");
            }
            self.fail_file_promises(transfer_id, "transfer cancelled");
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
        let active = self.file_transfers.get(&transfer_id).is_some_and(|transfer| {
            !transfer.finalized && transfer.snapshot.status != FileTransferStatus::Cancelled
        });
        if !active {
            return;
        }
        let drag = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| transfer.snapshot.trigger == FileTransferTrigger::DragDrop);
        let clipboard = self.file_transfers.get(&transfer_id).is_some_and(|transfer| {
            transfer.snapshot.direction == FileTransferDirection::Incoming
                && transfer.snapshot.trigger == FileTransferTrigger::Clipboard
        });
        let cleanup = self.file_transfers.get(&transfer_id).and_then(|transfer| {
            match &transfer.role {
                ManagedFileTransferRole::Incoming {
                    items,
                    destination: Some(destination),
                    ..
                } => Some((destination.clone(), items.clone())),
                _ => None,
            }
        });
        if let Some(transfer) = self.file_transfers.get_mut(&transfer_id) {
            transfer.cancellation.cancel();
            transfer.finalized = true;
            if transfer.snapshot.status != FileTransferStatus::Cancelled {
                transfer.snapshot.status = FileTransferStatus::Failed;
                transfer.snapshot.error = error.clone();
            }
        }
        if let Some(bridge) = self.file_bridge.as_ref() {
            let _ = bridge.cancel_drag_release_latch(&transfer_id.to_string());
        }
        if drag && let Some(bridge) = self.file_bridge.as_ref() {
            bridge.cancel_drag(&transfer_id.to_string(), &error);
        }
        self.fail_file_promises(transfer_id, &error);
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
        if let Some(bridge) = self.file_bridge.as_ref() {
            let _ = bridge.cancel_drag_release_latch(&transfer_id.to_string());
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
                let promises = match &transfer.role {
                    ManagedFileTransferRole::Incoming { promises, .. } => promises.clone(),
                    _ => Vec::new(),
                };
                let mut errors = Vec::new();
                if let Some(bridge) = self.file_bridge.as_ref() {
                    for promise in promises {
                        if let Err(error) = bridge.complete_promise(
                            &transfer_id.to_string(),
                            &promise.promise_id,
                            &promise.destination_path,
                        ) {
                            errors.push(error);
                        }
                    }
                } else {
                    errors.push("native file drag bridge is unavailable".to_owned());
                }
                if !errors.is_empty() {
                    self.fail_file_transfer(transfer_id, errors.join("; "));
                }
            }
        }
    }

    fn fail_file_promises(&self, transfer_id: FileTransferId, error: &str) {
        let Some(transfer) = self.file_transfers.get(&transfer_id) else {
            return;
        };
        let ManagedFileTransferRole::Incoming { promises, .. } = &transfer.role else {
            return;
        };
        if let Some(bridge) = self.file_bridge.as_ref() {
            for promise in promises {
                let _ = bridge.fail_promise(
                    &transfer_id.to_string(),
                    &promise.promise_id,
                    &promise.destination_path,
                    error,
                );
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
