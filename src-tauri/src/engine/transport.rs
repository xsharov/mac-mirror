impl Engine {
    fn send_reliable_input(
        &mut self,
        id: DeviceId,
        transfer_id: TransferId,
        event: protocol::InputEvent,
    ) {
        let Some(session_id) = self
            .connection_key_for_peer(id)
            .and_then(|key| self.connections.get(&key))
            .map(|connection| connection.session_id)
        else {
            return;
        };
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1);
        self.send_control(
            id,
            WireMessage::Input {
                session_id,
                transfer_id,
                sequence,
                event,
            },
        );
        #[cfg(windows)]
        if let Some(control) = self.control.as_mut()
            && control.active_peer == id
            && control.transfer_id == transfer_id
        {
            let previous = control.last_reliable_sequence.replace(sequence);
            if self.settings.bluetooth_keyboard
                && let protocol::InputEvent::Keyboard(key) = event
            {
                self.publish_key(id, transfer_id, sequence, previous, key);
            }
        }
    }

    fn send_control(&self, id: DeviceId, message: WireMessage) {
        let Some(connection_id) = self.connection_key_for_peer(id) else {
            return;
        };
        let Some(connection) = self.connections.get(&connection_id) else {
            return;
        };
        if connection.control_failed.get() {
            return;
        }
        let low_priority = matches!(
            &message,
            WireMessage::Clipboard { .. } | WireMessage::Ping { .. } | WireMessage::Pong { .. }
        );
        match connection.control_tx.try_send(message) {
            Ok(()) => {}
            Err(tokio_mpsc::error::TrySendError::Full(_)) if low_priority => {}
            Err(error) => {
                let reason = match error {
                    tokio_mpsc::error::TrySendError::Full(_) => "control queue is full",
                    tokio_mpsc::error::TrySendError::Closed(_) => "control connection closed",
                };
                connection.control_failed.set(true);
                let disconnect = NetworkEvent::Disconnected(
                    connection_id,
                    connection.session_id,
                    reason.to_owned(),
                );
                if let Err(tokio_mpsc::error::TrySendError::Full(event)) =
                    self.event_tx.try_send(disconnect)
                {
                    let tx = self.event_tx.clone();
                    tokio::task::spawn_local(async move {
                        let _ = tx.send(event).await;
                    });
                }
            }
        }
    }

    async fn install_connection(&mut self, connection: Connection) {
        let id = connection.key_id;
        if self
            .connections
            .get(&id)
            .is_some_and(|current| current.remote_device_id != connection.remote_device_id)
        {
            return;
        }
        let preferred_outbound = self.settings.device_id < connection.remote_device_id;
        let incoming_preferred = connection.outbound == preferred_outbound;
        let existing = self
            .connections
            .iter()
            .find(|(_, existing)| existing.remote_device_id == connection.remote_device_id)
            .map(|(existing_id, existing)| {
                (*existing_id, existing.outbound, existing.remote_device_id)
            });
        let replace = match existing {
            None => true,
            Some((_, existing_outbound, remote_device_id)) => {
                let existing_preferred =
                    existing_outbound == (self.settings.device_id < remote_device_id);
                incoming_preferred && !existing_preferred
            }
        };
        if !replace {
            return;
        }
        if let Some((existing_id, _, _)) = existing {
            let existing_peer_id = self.peer_id_for_connection(existing_id);
            self.fail_file_transfers_for_peer(existing_peer_id, "connection session was replaced");
            self.remote_clipboard_sequences.remove(&existing_peer_id);
            if self
                .control
                .as_ref()
                .is_some_and(|control| control.active_peer == existing_peer_id)
            {
                self.release_control().await;
            }
            if self
                .receiving
                .as_ref()
                .is_some_and(|receiving| receiving.device_id == existing_id)
                && let Some(receiving) = self.receiving.take()
            {
                self.destroy_receiving(receiving).await;
            }
            self.connections.remove(&existing_id);
        }
        diagnostics::event(
            "network.connected",
            serde_json::json!({"outbound":connection.outbound}),
        );
        self.connections.insert(id, connection);
        #[cfg(windows)]
        self.remember_wake_target(id);
        self.set_peer_status(id, PeerStatus::Connected, None);
        self.refresh_file_drag_edges();
    }
}
