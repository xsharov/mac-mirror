impl Engine {
    fn inbound_enabled(&self, hello: &Hello, address: SocketAddr) -> bool {
        hello.device_id != self.settings.device_id
            && hello.udp_port != 0
            && self
                .peer_at(SocketAddr::new(address.ip(), hello.udp_port))
                .is_none_or(|peer| peer.enabled)
    }

    async fn accept_connection(
        &mut self,
        hello: Hello,
        address: SocketAddr,
        mut writer: WriteHalf<TcpStream>,
        reader: ReadHalf<TcpStream>,
    ) {
        let session_id = rand::rng().random();
        let approved = WireMessage::Approved {
            session_id,
            device_id: self.settings.device_id,
            device_name: protocol::handshake_device_name(&self.settings.device_name),
            udp_port: self.settings.listen_port,
        };
        if !matches!(
            timeout(
                CONTROL_WRITE_TIMEOUT,
                protocol::write_handshake_frame(&mut writer, &approved),
            )
            .await,
            Ok(Ok(()))
        ) {
            return;
        }
        let key_id = self
            .peer_at(SocketAddr::new(address.ip(), hello.udp_port))
            .map(|peer| peer.id)
            .unwrap_or(hello.device_id);
        let connection = make_connection(
            key_id,
            hello.clone(),
            address,
            session_id,
            writer,
            reader,
            self.event_tx.clone(),
            false,
        );
        self.install_connection(connection).await;
    }

    async fn approve(&mut self, id: uuid::Uuid) -> Result<(), String> {
        let pending = self
            .pending
            .get(&id)
            .ok_or("approval request no longer exists")?;
        if pending.requested_at.elapsed() >= APPROVAL_TIMEOUT
            || !self.inbound_enabled(&pending.hello, pending.address)
        {
            self.pending.remove(&id);
            return Err("approval request is no longer valid".to_owned());
        }
        let mut settings = self.settings.clone();
        settings.approve(pending.hello.device_id);
        self.persist(&settings)?;
        self.settings = settings;
        let pending = self
            .pending
            .remove(&id)
            .ok_or("approval request no longer exists")?;
        self.accept_connection(
            pending.hello,
            pending.address,
            pending.writer,
            pending.reader,
        )
        .await;
        Ok(())
    }

    async fn reject(&mut self, id: uuid::Uuid) -> Result<(), String> {
        let mut pending = self
            .pending
            .remove(&id)
            .ok_or("approval request no longer exists")?;
        timeout(
            CONTROL_WRITE_TIMEOUT,
            protocol::write_handshake_frame(
                &mut pending.writer,
                &WireMessage::Rejected {
                    reason: "rejected by user".to_owned(),
                },
            ),
        )
        .await
        .map_err(|_| "rejection write timed out".to_owned())?
        .map_err(|error| error.to_string())
    }

    async fn add_peer(&mut self, peer: PeerConfig) -> Result<DeviceId, String> {
        let address = normalize_address(&peer.address, self.settings.listen_port)?;
        if self.peer_at(address).is_some() {
            return Err("a peer with this address already exists".to_owned());
        }
        let id = peer.id;
        let mut settings = self.settings.clone();
        settings.peers.push(peer.clone());
        self.persist(&settings)?;
        self.settings = settings;
        self.rebuild_capture_barriers().await;
        self.refresh_snapshot();
        if !peer.enabled {
            if let Some(key) = self.connection_key_for_peer(id) {
                self.connections.remove(&key);
            }
        } else if self.connection_key_for_peer(id).is_some() {
            self.set_peer_status(id, PeerStatus::Connected, None);
        } else {
            self.spawn_connect(peer);
        }
        Ok(id)
    }

    async fn update_peer(&mut self, peer: PeerConfig) -> Result<(), String> {
        let enabled = peer.enabled;
        let id = peer.id;
        let endpoint_changed =
            self.settings.peer(id).ok_or("peer not found")?.address != peer.address;
        if endpoint_changed {
            let address = normalize_address(&peer.address, self.settings.listen_port)?;
            if self.peer_at(address).is_some_and(|other| other.id != id) {
                return Err("a peer with this address already exists".to_owned());
            }
        }
        let mut settings = self.settings.clone();
        *settings.peer_mut(id).ok_or("peer not found")? = peer.clone();
        self.persist(&settings)?;
        let connection_id = self.connection_key_for_peer(id);
        if !enabled || endpoint_changed {
            #[cfg(windows)]
            self.wake_targets.remove(&id);
            self.cancel_connect(id);
            self.remote_clipboard_sequences.remove(&id);
            self.fail_file_transfers_for_peer(id, "peer configuration changed");
            if self
                .control
                .as_ref()
                .is_some_and(|control| control.active_peer == id)
            {
                self.release_control().await;
            }
            if let Some(connection_id) = connection_id {
                if self
                    .receiving
                    .as_ref()
                    .is_some_and(|receiving| receiving.device_id == connection_id)
                    && let Some(receiving) = self.receiving.take()
                {
                    self.destroy_receiving(receiving).await;
                }
                self.connections.remove(&connection_id);
            }
        }
        self.settings = settings;
        self.rebuild_capture_barriers().await;
        self.refresh_snapshot();
        if enabled && self.connection_key_for_peer(id).is_none() {
            self.spawn_connect(peer);
        }
        Ok(())
    }

    #[cfg(windows)]
    async fn set_login_key(&mut self, id: DeviceId, key: Option<boot::channel::Key>) -> Result<(), String> {
        let peer = self.settings.peer(id).ok_or("Device not found.")?.clone();
        crate::startup::save_login_key(id, key)?;
        self.cancel_connect(id);
        if self.login_connection(id) {
            self.disconnect(id, "Login pairing changed".into()).await;
        } else if self.connection_key_for_peer(id).is_none() {
            self.spawn_connect(peer);
        }
        Ok(())
    }

    async fn remove_peer(&mut self, id: DeviceId) -> Result<(), String> {
        let mut settings = self.settings.clone();
        settings.remove_peer(id).ok_or("peer not found")?;
        self.persist(&settings)?;
        #[cfg(windows)]
        if let Err(error) = crate::startup::save_login_key(id, None) {
            self.set_error(error);
        }
        #[cfg(windows)]
        self.wake_targets.remove(&id);
        let connection_id = self.connection_key_for_peer(id);
        self.cancel_connect(id);
        self.remote_clipboard_sequences.remove(&id);
        self.fail_file_transfers_for_peer(id, "peer was removed");
        if self
            .control
            .as_ref()
            .is_some_and(|control| control.active_peer == id)
        {
            self.release_control().await;
        }
        if let Some(connection_id) = connection_id {
            if self
                .receiving
                .as_ref()
                .is_some_and(|receiving| receiving.device_id == connection_id)
                && let Some(receiving) = self.receiving.take()
            {
                self.destroy_receiving(receiving).await;
            }
            self.connections.remove(&connection_id);
        }
        self.settings = settings;
        self.rebuild_capture_barriers().await;
        self.refresh_snapshot();
        Ok(())
    }

    async fn update_settings(&mut self, request: crate::SettingsRequest) -> Result<(), String> {
        let crate::SettingsRequest {
            device_name,
            listen_port,
            clipboard_enabled,
            clipboard_shortcuts,
            swap_command_control,
            windows_layout_switch,
            linear_mouse_movement,
            predict_mouse_movement,
            bluetooth_mouse,
            bluetooth_keyboard,
            mirror_media_keys,
            windows_text_shortcuts,
            windows_russian_layout,
        } = request;
        if listen_port == 0 {
            return Err("listen port must be between 1 and 65535".to_owned());
        }
        protocol::validate_device_name(device_name.trim()).map_err(|error| error.to_string())?;
        let settings = AppSettings {
            device_name: device_name.trim().to_owned(),
            listen_port,
            clipboard_enabled,
            clipboard_shortcuts,
            swap_command_control,
            windows_layout_switch,
            linear_mouse_movement,
            predict_mouse_movement,
            bluetooth_mouse,
            bluetooth_keyboard,
            mirror_media_keys,
            windows_text_shortcuts,
            windows_russian_layout,
            ..self.settings.clone()
        };
        self.persist(&settings)?;
        if self.settings.bluetooth_mouse != bluetooth_mouse
            || self.settings.bluetooth_keyboard != bluetooth_keyboard
        {
            for connection in self.connections.values_mut() {
                connection.bluetooth = None;
            }
        }
        self.settings = settings;
        if let Some(clipboard) = &self.clipboard {
            let _ = clipboard.set_enabled(clipboard_enabled);
        }
        self.refresh_snapshot();
        Ok(())
    }

    async fn rebuild_capture_barriers(&mut self) {
        if let Some(capture) = self.capture.as_mut() {
            let handles = self.capture_handles.keys().copied().collect::<Vec<_>>();
            for handle in handles {
                let _ = capture.destroy(handle).await;
            }
            self.capture_handles.clear();
            for peer in self.settings.peers.iter().filter(|peer| peer.enabled) {
                let handle = self.next_handle;
                self.next_handle += 1;
                if capture
                    .create(handle, to_capture_edge(peer.edge))
                    .await
                    .is_ok()
                {
                    self.capture_handles.insert(handle, peer.id);
                }
            }
        }
        if let Some(bridge) = self.file_bridge.as_ref() {
            let edges = self
                .settings
                .peers
                .iter()
                .filter(|peer| peer.enabled && self.desktop_connection(peer.id).is_some())
                .map(|peer| peer.edge)
                .collect::<Vec<_>>();
            if let Err(error) = bridge.configure_edges(edges) {
                self.set_error(error);
            }
        }
    }

    async fn release_control(&mut self) {
        let Some(control) = self.control.take() else {
            if let Some(capture) = self.capture.as_mut() {
                let _ = capture.release().await;
            }
            return;
        };
        let session_id = self
            .connection_key_for_peer(control.active_peer)
            .and_then(|id| self.connections.get(&id))
            .map(|connection| connection.session_id);
        if let Some(session_id) = session_id {
            for key in control.pressed_keys {
                self.send_reliable_input(
                    control.active_peer,
                    control.transfer_id,
                    protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                        time: 0,
                        key,
                        state: 0,
                    }),
                );
            }
            self.send_reliable_input(
                control.active_peer,
                control.transfer_id,
                protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Modifiers {
                    depressed: 0,
                    latched: 0,
                    locked: 0,
                    group: 0,
                }),
            );
            self.send_control(
                control.active_peer,
                WireMessage::Leave {
                    session_id,
                    transfer_id: control.transfer_id,
                },
            );
        }
        if let Some(capture) = self.capture.as_mut() {
            let _ = capture.release().await;
        }
        self.snapshot.active_peer = None;
        self.set_peer_status(control.active_peer, PeerStatus::Connected, None);
        self.switch_monitor(control.active_peer, true);
    }

    async fn destroy_receiving(&mut self, mut receiving: ReceivingState) {
        if let Some(emulation) = self.emulation.as_ref() {
            for event in receiving.shortcut_state.release_all() {
                let _ = emulation.consume(event.into(), receiving.return_handle);
            }
            for button in receiving.pressed_buttons.drain() {
                let _ = emulation.consume(
                    input_event::Event::Pointer(input_event::PointerEvent::Button {
                        time: 0,
                        button,
                        state: 0,
                    }),
                    receiving.return_handle,
                );
            }
            emulation.destroy(receiving.return_handle).await;
        }
        if let Some(capture) = self.capture.as_mut() {
            #[cfg(target_os = "macos")]
            let _ = capture.release().await;
            let _ = capture.destroy(receiving.return_handle).await;
        }
        self.snapshot.controlled_by = None;
        self.set_peer_status(receiving.device_id, PeerStatus::Connected, None);
        self.switch_monitor(receiving.device_id, true);
    }

    async fn disconnect(&mut self, id: DeviceId, error: String) {
        let peer_id = self.peer_id_for_connection(id);
        let lost_session = if let Some(connection) = self.connections.remove(&id) {
            let reason = match error.as_str() {
                "connection timed out" => "heartbeat_timeout",
                "connection closed" => "closed",
                "control write timed out" => "write_timeout",
                "control queue is full" => "queue_full",
                "control connection closed" => "writer_closed",
                _ => "io",
            };
            diagnostics::event(
                "network.disconnected",
                serde_json::json!({
                    "reason":reason, "last_seen_ms":connection.last_seen.elapsed().as_millis(),
                }),
            );
            true
        } else {
            false
        };
        self.refresh_file_drag_edges();
        self.remote_clipboard_sequences.remove(&peer_id);
        self.fail_file_transfers_for_peer(peer_id, &error);
        if self
            .control
            .as_ref()
            .is_some_and(|control| control.active_peer == peer_id)
        {
            self.release_control().await;
        }
        if self
            .receiving
            .as_ref()
            .is_some_and(|receiving| receiving.device_id == id)
            && let Some(receiving) = self.receiving.take()
        {
            self.destroy_receiving(receiving).await;
        }
        self.set_peer_status(peer_id, PeerStatus::Disconnected, Some(error));
        if let Some(peer) = self
            .settings
            .peer(peer_id)
            .filter(|peer| peer.enabled)
            .cloned()
        {
            let delay = if lost_session {
                RECONNECT_MIN_DELAY
            } else {
                RECONNECT_DELAY
            };
            self.schedule_connect(peer, delay);
        }
    }

    async fn drain_clipboard(&mut self) {
        if !self.settings.clipboard_enabled {
            return;
        }
        let Some(clipboard) = &mut self.clipboard else {
            return;
        };
        let event = match clipboard.try_recv_latest() {
            Ok(Some(event)) => event,
            Ok(None) => return,
            Err(error) => {
                self.clipboard_error = Some(error.to_string());
                self.clipboard.take();
                return;
            }
        };
        if let Some(observation) = event.observation
            && !self
                .clipboard_arbiter
                .observe(observation.generation, ClipboardContentKind::Regular)
        {
            return;
        }
        let payload = event.payload;
        self.note_local_clipboard_change();
        self.supersede_outgoing_file_clipboards();
        if !payload.fits_frame() {
            self.clipboard_error =
                Some("clipboard item exceeds the 64 MiB message limit".to_owned());
            return;
        }
        self.clipboard_error = None;
        let ids = self.connections.keys().copied().collect::<Vec<_>>();
        for id in ids {
            if let Some(connection) = self.connections.get(&id).filter(|c| !c.login_only) {
                self.send_control(
                    id,
                    WireMessage::Clipboard {
                        session_id: connection.session_id,
                        sequence: self.next_sequence,
                        payload: payload.clone(),
                    },
                );
                self.next_sequence = self.next_sequence.wrapping_add(1);
            }
        }
    }
}
