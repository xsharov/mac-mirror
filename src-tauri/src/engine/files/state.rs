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
        let names = items.iter().map(|item| item.name.clone()).collect::<Vec<_>>();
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
        while self.file_transfers.len() > 32 {
            let oldest = self
                .file_transfers
                .iter()
                .filter(|(_, transfer)| is_terminal_status(transfer.snapshot.status))
                .min_by_key(|(_, transfer)| transfer.order)
                .map(|(id, _)| *id);
            let Some(oldest) = oldest else { break };
            self.file_transfers.remove(&oldest);
        }
    }
}
