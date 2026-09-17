impl Engine {
    fn new_file_transfer_snapshot(
        &self,
        transfer_id: FileTransferId,
        peer_id: DeviceId,
        direction: FileTransferDirection,
        trigger: FileTransferTrigger,
        items: &[FileOfferItem],
        status: FileTransferStatus,
    ) -> FileTransferSnapshot {
        let names = items
            .iter()
            .map(|item| item.name.clone())
            .collect::<Vec<_>>();
        FileTransferSnapshot {
            id: transfer_id.to_string(),
            direction,
            trigger,
            status,
            peer_name: self.file_peer_name(peer_id),
            display_name: display_name(&names),
            item_count: items.len(),
            bytes_done: 0,
            total_bytes: items
                .iter()
                .filter_map(|item| item.size)
                .fold(0_u64, u64::saturating_add),
            current_path: String::new(),
            destination: String::new(),
            error: String::new(),
        }
    }

    fn file_peer_name(&self, peer_id: DeviceId) -> String {
        if let Some(peer) = self.settings.peer(peer_id)
            && !peer.name.trim().is_empty()
        {
            return peer.name.clone();
        }
        self.connection_key_for_peer(peer_id)
            .and_then(|id| self.connections.get(&id))
            .map(|connection| connection.remote_device_name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| peer_id.to_string())
    }

    fn file_transfer_id(&self, value: &str) -> Option<FileTransferId> {
        self.file_transfers
            .keys()
            .copied()
            .find(|id| id.to_string() == value)
    }

    fn pending_incoming_file_clipboard(&self) -> Option<FileTransferId> {
        self.file_transfers
            .iter()
            .filter(|(_, transfer)| {
                transfer.snapshot.direction == FileTransferDirection::Incoming
                    && transfer.snapshot.trigger == FileTransferTrigger::Clipboard
                    && !is_terminal_status(transfer.snapshot.status)
            })
            .max_by_key(|(_, transfer)| transfer.order)
            .map(|(id, _)| *id)
    }

    fn complete_deferred_file_paste(&mut self, transfer_id: FileTransferId) {
        let handle = self.receiving.as_mut().and_then(|receiving| {
            (receiving.deferred_file_paste == Some(transfer_id)).then(|| {
                receiving.deferred_file_paste = None;
                receiving.return_handle
            })
        });
        let (Some(handle), Some(emulation)) = (handle, self.emulation.as_ref()) else {
            return;
        };
        let modifier = shortcut_left_modifier_key(native_shortcut_modifier());
        for event in [
            shortcut_key_input(0, modifier, 1),
            shortcut_key_input(0, SHORTCUT_KEY_V, 1),
            shortcut_key_input(0, SHORTCUT_KEY_V, 0),
            shortcut_key_input(0, modifier, 0),
        ] {
            let _ = emulation.consume(normalize_emulated_input(event).into(), handle);
        }
    }

    fn clear_deferred_file_paste(&mut self, transfer_id: FileTransferId) {
        if let Some(receiving) = self.receiving.as_mut()
            && receiving.deferred_file_paste == Some(transfer_id)
        {
            receiving.deferred_file_paste = None;
        }
    }

    fn prune_file_transfers(&mut self) {
        prune_file_transfer_history(&mut self.file_transfers);
    }
}

fn prune_file_transfer_history(transfers: &mut HashMap<FileTransferId, ManagedFileTransfer>) {
    while transfers.len() > 32 {
        let oldest = transfers
            .iter()
            .filter(|(_, transfer)| {
                transfer.finalized && is_terminal_status(transfer.snapshot.status)
            })
            .min_by_key(|(_, transfer)| transfer.order)
            .map(|(id, _)| *id);
        let Some(oldest) = oldest else { break };
        transfers.remove(&oldest);
    }
}

#[cfg(test)]
mod file_transfer_history_tests {
    use super::*;

    fn transfer(order: u64, finalized: bool, destination: PathBuf) -> ManagedFileTransfer {
        let binding = TransferBinding::random(3);
        ManagedFileTransfer {
            snapshot: FileTransferSnapshot {
                id: binding.transfer_id.to_string(),
                direction: FileTransferDirection::Incoming,
                trigger: FileTransferTrigger::DragDrop,
                status: FileTransferStatus::Completed,
                peer_name: "peer".to_owned(),
                display_name: "report.txt".to_owned(),
                item_count: 1,
                bytes_done: 4,
                total_bytes: 4,
                current_path: String::new(),
                destination: destination.display().to_string(),
                error: String::new(),
            },
            binding,
            peer_id: DeviceId::new(),
            cancellation: CancellationToken::default(),
            clipboard_epoch: None,
            finalized,
            role: ManagedFileTransferRole::Incoming {
                items: Vec::new(),
                destination: Some(destination),
                started: true,
                attempts: 1,
                shelf_updated_at: None,
            },
            order,
        }
    }

    #[test]
    fn pruning_retains_unfinalized_completion_and_keeps_staged_files() {
        let cache = tempfile::tempdir().unwrap();
        let staged = cache.path().join("report.txt");
        std::fs::write(&staged, b"data").unwrap();
        let mut transfers = HashMap::new();
        let pending = transfer(0, false, cache.path().to_path_buf());
        let pending_id = pending.binding.transfer_id;
        transfers.insert(pending_id, pending);
        let oldest = transfer(1, true, cache.path().to_path_buf());
        let oldest_id = oldest.binding.transfer_id;
        transfers.insert(oldest_id, oldest);
        for order in 2..34 {
            let transfer = transfer(order, true, cache.path().to_path_buf());
            transfers.insert(transfer.binding.transfer_id, transfer);
        }

        prune_file_transfer_history(&mut transfers);

        assert_eq!(transfers.len(), 32);
        assert!(transfers.contains_key(&pending_id));
        assert!(!transfers.contains_key(&oldest_id));
        assert_eq!(std::fs::read(staged).unwrap(), b"data");
    }
}

#[cfg(test)]
mod file_transfer_progress_tests {
    include!("progress_tests.rs");
}
