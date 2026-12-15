impl Engine {
    fn cleanup_stale_file_clipboard_cache(&self) {
        let root = file_clipboard_cache_root();
        tokio::task::spawn_local(async move {
            let Ok(mut entries) = tokio::fs::read_dir(&root).await else {
                return;
            };
            while let Ok(Some(entry)) = entries.next_entry().await {
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if uuid::Uuid::parse_str(&name).is_err() {
                    continue;
                }
                let stale = entry
                    .metadata()
                    .await
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .is_some_and(|age| age >= Duration::from_secs(7 * 24 * 60 * 60));
                if stale {
                    let _ = tokio::fs::remove_dir_all(entry.path()).await;
                }
            }
        });
    }

    fn file_clipboard_targets(&self) -> Vec<DeviceId> {
        if let Some(receiving) = self.receiving.as_ref() {
            return vec![self.peer_id_for_connection(receiving.device_id)];
        }
        if let Some(control) = self.control.as_ref() {
            return self.desktop_connection(control.active_peer)
                .map(|_| control.active_peer).into_iter().collect();
        }
        self.connections
            .values()
            .filter(|connection| !connection.login_only)
            .map(|connection| self.peer_id_for_connection(connection.key_id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect()
    }

    fn apply_remote_clipboard(
        &mut self,
        connection_id: DeviceId,
        session_id: SessionId,
        sequence: u64,
        payload: protocol::ClipboardPayload,
    ) {
        let peer_id = self.peer_id_for_connection(connection_id);
        if self
            .accept_remote_clipboard_generation(peer_id, session_id, sequence)
            .is_none()
        {
            return;
        }
        if let Some(clipboard) = &self.clipboard {
            let _ = clipboard.apply(payload);
        }
    }

    fn accept_remote_clipboard_generation(
        &mut self,
        peer_id: DeviceId,
        session_id: SessionId,
        sequence: u64,
    ) -> Option<u64> {
        if self
            .remote_clipboard_sequences
            .get(&peer_id)
            .is_some_and(|(current_session, current_sequence)| {
                *current_session == session_id && sequence <= *current_sequence
            })
        {
            return None;
        }
        self.remote_clipboard_sequences
            .insert(peer_id, (session_id, sequence));
        Some(self.advance_clipboard_epoch())
    }

    fn note_local_clipboard_change(&mut self) {
        self.advance_clipboard_epoch();
    }

    fn advance_clipboard_epoch(&mut self) -> u64 {
        self.latest_clipboard_epoch = self.latest_clipboard_epoch.wrapping_add(1).max(1);
        if let Some(id) = self.active_file_clipboard.take() {
            self.schedule_file_clipboard_cleanup(id);
        }
        let stale = self
            .file_transfers
            .iter()
            .filter(|(_, transfer)| {
                transfer.snapshot.direction == FileTransferDirection::Incoming
                    && transfer.snapshot.trigger == FileTransferTrigger::Clipboard
                    && !is_terminal_status(transfer.snapshot.status)
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in stale {
            self.cancel_file_transfer_id(id, true);
        }
        self.latest_clipboard_epoch
    }

    fn supersede_outgoing_file_clipboards(&mut self) {
        let ids = self
            .file_transfers
            .iter()
            .filter(|(_, transfer)| {
                transfer.snapshot.direction == FileTransferDirection::Outgoing
                    && transfer.snapshot.trigger == FileTransferTrigger::Clipboard
                    && !is_terminal_status(transfer.snapshot.status)
            })
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in ids {
            self.cancel_file_transfer_id(id, true);
        }
    }

    fn schedule_file_clipboard_cleanup(&self, transfer_id: FileTransferId) {
        let path = file_clipboard_destination(transfer_id);
        tokio::task::spawn_local(async move {
            sleep(Duration::from_secs(24 * 60 * 60)).await;
            if let Err(error) = tokio::fs::remove_dir_all(&path).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("could not clean file clipboard cache: {error}");
            }
        });
    }
}
