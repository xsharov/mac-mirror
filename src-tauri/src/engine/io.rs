impl Engine {
    async fn handle_network(&mut self, event: NetworkEvent) {
        match event {
            NetworkEvent::InboundHello {
                hello,
                address,
                writer,
                reader,
                admission,
            } => {
                if !self.inbound_enabled(&hello, address) {
                    return;
                }
                if self.settings.is_approved(hello.device_id) {
                    self.accept_connection(hello, address, writer, reader).await;
                } else {
                    if !pending_has_capacity(
                        self.pending
                            .values()
                            .filter(|pending| pending.hello.device_id != hello.device_id)
                            .map(|pending| pending.address.ip()),
                        address.ip(),
                    ) {
                        return;
                    }
                    self.pending
                        .retain(|_, pending| pending.hello.device_id != hello.device_id);
                    self.pending.insert(
                        uuid::Uuid::new_v4(),
                        PendingConnection {
                            hello,
                            address,
                            writer,
                            reader,
                            requested_at: std::time::Instant::now(),
                            requested_at_ms: now_ms(),
                            _admission: admission,
                        },
                    );
                    self.refresh_snapshot();
                }
            }
            NetworkEvent::ConnectResult(id, attempt, result) => {
                if self
                    .connecting
                    .get(&id)
                    .is_none_or(|task| task.id() != attempt)
                {
                    return;
                }
                self.connecting.remove(&id);
                match result {
                    Ok(connection) => self.install_connection(connection).await,
                    Err(_) if self.connection_key_for_peer(id).is_some() => {}
                    Err(ConnectError::Failed(error)) => self.disconnect(id, error).await,
                    Err(ConnectError::Rejected(error)) => {
                        self.set_peer_status(id, PeerStatus::Error, Some(error));
                    }
                }
            }
            NetworkEvent::Wire(id, session_id, message) => {
                if self.valid_session(id, session_id) {
                    self.handle_wire(id, message).await;
                }
            }
            NetworkEvent::Disconnected(id, session_id, error) => {
                if self.valid_session(id, session_id) {
                    self.disconnect(id, error).await;
                }
            }
            NetworkEvent::Input(address, datagram, queued_at) => {
                diagnostics::elapsed(Timing::NetworkQueue, queued_at.elapsed());
                self.handle_input(address, datagram).await;
            }
            NetworkEvent::InboundTransfer {
                binding,
                address,
                writer,
                reader,
                admission: _admission,
            } => {
                self.handle_inbound_transfer(binding, address, reader, writer)
                    .await;
            }
            NetworkEvent::TransferPrepared(result, transfer_id) => {
                self.handle_transfer_prepared(transfer_id, result).await;
            }
            NetworkEvent::TransferProgress(progress) => self.handle_transfer_progress(progress),
            NetworkEvent::TransferFinished(transfer_id, result) => {
                self.handle_transfer_finished(transfer_id, result).await;
            }
            NetworkEvent::TransferRetry(transfer_id, generation) => {
                self.retry_outgoing_file_transfer(transfer_id, generation)
                    .await;
            }
            NetworkEvent::TransferDeadline(transfer_id, generation) => {
                self.handle_incoming_transfer_deadline(transfer_id, generation);
            }
            NetworkEvent::ListenerError(error) => self.set_error(error),
        }
    }

    async fn handle_wire(&mut self, id: DeviceId, message: WireMessage) {
        if let Some(connection) = self.connections.get_mut(&id) {
            connection.last_seen = std::time::Instant::now();
        }
        match message {
            WireMessage::Enter {
                session_id,
                transfer_id,
                edge,
                ..
            } => {
                if !self.valid_session(id, session_id) {
                    return;
                }
                if self.receiving.as_ref().is_some_and(|receiving| {
                    receiving.device_id == id && receiving.transfer_id == transfer_id
                }) {
                    self.send_control(
                        id,
                        WireMessage::Ack {
                            session_id,
                            transfer_id,
                        },
                    );
                    return;
                }
                self.release_control().await;
                if let Some(previous) = self.receiving.take() {
                    self.destroy_receiving(previous).await;
                }
                if self.capture.is_none() || self.emulation.is_none() {
                    self.send_control(
                        id,
                        WireMessage::Leave {
                            session_id,
                            transfer_id,
                        },
                    );
                    return;
                }
                let handle = self.next_handle;
                self.next_handle += 1;
                let capture_created = self
                    .capture
                    .as_mut()
                    .expect("capture checked")
                    .create(handle, to_capture_edge(edge))
                    .await
                    .is_ok();
                if !capture_created {
                    if let Some(capture) = self.capture.as_mut() {
                        let _ = capture.destroy(handle).await;
                    }
                    self.send_control(
                        id,
                        WireMessage::Leave {
                            session_id,
                            transfer_id,
                        },
                    );
                    return;
                }
                let emulation_created = self
                    .emulation
                    .as_ref()
                    .expect("emulation checked")
                    .create(handle as EmulationHandle)
                    .await
                    .is_ok();
                if !emulation_created {
                    if let Some(capture) = self.capture.as_mut() {
                        let _ = capture.destroy(handle).await;
                    }
                    self.send_control(
                        id,
                        WireMessage::Leave {
                            session_id,
                            transfer_id,
                        },
                    );
                    return;
                }
                self.receiving = Some(ReceivingState {
                    device_id: id,
                    transfer_id,
                    return_handle: handle,
                    last_reliable_sequence: None,
                    last_udp_sequence: None,
                    pressed_buttons: HashSet::new(),
                    layout_switch: {
                        #[cfg(target_os = "macos")]
                        {
                            LayoutSwitchState::default()
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            LayoutSwitchState
                        }
                    },
                    shortcut_state: ClipboardShortcutState::default(),
                    deferred_file_paste: None,
                });
                self.snapshot.controlled_by = Some(self.peer_id_for_connection(id));
                self.set_peer_status(id, PeerStatus::ReceivingInput, None);
                self.send_control(
                    id,
                    WireMessage::Ack {
                        session_id,
                        transfer_id,
                    },
                );
                self.switch_monitor(id, false);
            }
            WireMessage::Ack {
                session_id,
                transfer_id,
            } => {
                if self.valid_session(id, session_id) {
                    let peer_id = self.peer_id_for_connection(id);
                    let acknowledged = if let Some(control) = self.control.as_mut() {
                        if control.active_peer == peer_id
                            && control.transfer_id == transfer_id
                            && !control.acknowledged
                        {
                            control.acknowledged = true;
                            Some((
                                control.transfer_id,
                                std::mem::take(&mut control.pending_inputs),
                            ))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((transfer_id, pending_inputs)) = acknowledged {
                        self.set_peer_status(peer_id, PeerStatus::SendingInput, None);
                        self.switch_monitor(peer_id, false);
                        for event in pending_inputs {
                            self.send_input(peer_id, transfer_id, event);
                        }
                    }
                }
            }
            WireMessage::Leave {
                session_id,
                transfer_id,
            } => {
                if self.valid_session(id, session_id) {
                    let peer_id = self.peer_id_for_connection(id);
                    if self
                        .control
                        .as_ref()
                        .is_some_and(|c| c.active_peer == peer_id && c.transfer_id == transfer_id)
                    {
                        self.release_control().await;
                    }
                    if self
                        .receiving
                        .as_ref()
                        .is_some_and(|r| r.device_id == id && r.transfer_id == transfer_id)
                        && let Some(receiving) = self.receiving.take()
                    {
                        self.destroy_receiving(receiving).await;
                    }
                }
            }
            WireMessage::Input {
                session_id,
                transfer_id,
                sequence,
                event,
            } => {
                if self.valid_session(id, session_id) {
                    self.consume_input(id, transfer_id, sequence, event, true)
                        .await;
                }
            }
            WireMessage::Clipboard {
                session_id,
                sequence,
                payload,
            } => {
                if self.settings.clipboard_enabled && self.valid_session(id, session_id) {
                    self.apply_remote_clipboard(id, session_id, sequence, payload);
                }
            }
            WireMessage::FileOffer {
                binding,
                trigger,
                sequence,
                items,
            } => {
                self.handle_file_offer(id, binding, trigger, sequence, items)
                    .await
            }
            WireMessage::FileAccept {
                session_id,
                transfer_id,
            } => {
                if self.valid_session(id, session_id) {
                    self.handle_file_accept(id, transfer_id).await;
                }
            }
            WireMessage::FileReject {
                session_id,
                transfer_id,
                reason,
            }
            | WireMessage::FileFailed {
                session_id,
                transfer_id,
                reason,
            } => {
                if self.valid_session(id, session_id) {
                    let peer_id = self.peer_id_for_connection(id);
                    self.fail_remote_file_transfer(peer_id, transfer_id, reason);
                }
            }
            WireMessage::FileCancel {
                session_id,
                transfer_id,
            } => {
                if self.valid_session(id, session_id) {
                    let peer_id = self.peer_id_for_connection(id);
                    self.cancel_remote_file_transfer(peer_id, transfer_id);
                }
            }
            WireMessage::Ping { nonce } => self.send_control(id, WireMessage::Pong { nonce }),
            WireMessage::Pong { .. } => {}
            _ => {}
        }
    }

    async fn handle_input(&mut self, address: SocketAddr, datagram: InputDatagram) {
        let Some(receiving) = self.receiving.as_ref() else {
            diagnostics::count(Counter::UdpRejected);
            return;
        };
        let receiving_id = receiving.device_id;
        if receiving.transfer_id != datagram.transfer_id {
            diagnostics::count(Counter::UdpRejected);
            return;
        }
        let Some(connection) = self.connections.get(&receiving_id) else {
            return;
        };
        if connection.session_id != datagram.session_id || connection.address.ip() != address.ip() {
            diagnostics::count(Counter::UdpRejected);
            return;
        }
        self.consume_input(
            receiving_id,
            datagram.transfer_id,
            datagram.sequence,
            datagram.event,
            false,
        )
        .await;
    }

    async fn consume_input(
        &mut self,
        id: DeviceId,
        transfer_id: TransferId,
        sequence: u64,
        event: protocol::InputEvent,
        reliable: bool,
    ) {
        let Some(receiving) = self.receiving.as_mut() else {
            return;
        };
        if receiving.device_id != id || receiving.transfer_id != transfer_id {
            return;
        }
        if reliable {
            diagnostics::count(Counter::ReliableReceived);
            if receiving
                .last_reliable_sequence
                .is_some_and(|last| sequence <= last)
            {
                return;
            }
            receiving.last_reliable_sequence = Some(sequence);
        } else {
            if let Some(previous) = receiving.last_udp_sequence {
                if sequence <= previous {
                    diagnostics::count(Counter::UdpOutOfOrder);
                } else if sequence > previous.saturating_add(1) {
                    diagnostics::count(Counter::UdpSequenceJumps);
                }
            }
            receiving.last_udp_sequence = Some(
                receiving
                    .last_udp_sequence
                    .map_or(sequence, |previous| previous.max(sequence)),
            );
        }
        let receiving_handle = receiving.return_handle;
        if let protocol::InputEvent::Pointer(protocol::PointerEvent::Button {
            button, state, ..
        }) = event
        {
            if state == 0 {
                receiving.pressed_buttons.remove(&button);
            } else {
                receiving.pressed_buttons.insert(button);
            }
        }
        let layout_events = translate_layout_input(
            &mut receiving.layout_switch,
            event,
            self.settings.windows_layout_switch,
        );
        let events = layout_events
            .into_iter()
            .flat_map(|event| {
                translate_clipboard_shortcut(
                    &mut receiving.shortcut_state,
                    event,
                    self.settings.clipboard_shortcuts,
                )
            })
            .collect::<Vec<_>>();
        let shortcut_action = receiving.shortcut_state.take_action();
        if shortcut_action == Some(ClipboardShortcutAction::Paste)
            && let Some(transfer_id) = self.pending_incoming_file_clipboard()
        {
            if let Some(receiving) = self.receiving.as_mut() {
                receiving.deferred_file_paste = Some(transfer_id);
            }
            return;
        }
        for event in events {
            let result = self.emulation.as_ref().map(|emulation| {
                emulation.consume(normalize_emulated_input(event).into(), receiving_handle)
            });
            if let Some(Err(error)) = result {
                self.set_error(error);
            }
        }
    }

    async fn handle_capture(
        &mut self,
        event: Result<(CaptureHandle, CaptureEvent), input_capture::CaptureError>,
    ) {
        let Ok((handle, event)) = event else {
            self.set_error(event.err().map(|e| e.to_string()).unwrap_or_default());
            return;
        };
        if let Some(receiving) = self.receiving.as_ref()
            && receiving.return_handle == handle
            && matches!(event, CaptureEvent::Begin)
        {
            let id = receiving.device_id;
            let transfer_id = receiving.transfer_id;
            if let Some(connection) = self.connections.get(&id) {
                self.send_control(
                    id,
                    WireMessage::Leave {
                        session_id: connection.session_id,
                        transfer_id,
                    },
                );
            }
            if let Some(receiving) = self.receiving.take() {
                self.destroy_receiving(receiving).await;
            }
            return;
        }
        let Some(&peer_id) = self.capture_handles.get(&handle) else {
            return;
        };
        match event {
            CaptureEvent::Begin => {
                diagnostics::event("input.capture_begin", serde_json::json!({"handle":handle}));
                if self
                    .control
                    .as_ref()
                    .is_some_and(|control| control.active_peer != peer_id)
                {
                    self.release_control().await;
                }
                let Some(session_id) = self
                    .connection_key_for_peer(peer_id)
                    .and_then(|id| self.connections.get(&id))
                    .map(|connection| connection.session_id)
                else {
                    if let Some(capture) = self.capture.as_mut() {
                        let _ = capture.release().await;
                    }
                    return;
                };
                if let Some(transfer_id) = self
                    .control
                    .as_ref()
                    .filter(|control| control.active_peer == peer_id)
                    .map(|control| control.transfer_id)
                {
                    self.send_control(
                        peer_id,
                        WireMessage::Enter {
                            session_id,
                            transfer_id,
                            edge: self
                                .settings
                                .peer(peer_id)
                                .map(|peer| peer.edge.opposite())
                                .unwrap_or_default(),
                            position: 0.5,
                        },
                    );
                    return;
                }
                let transfer_id = rand::rng().random();
                self.control = Some(ControlState {
                    active_peer: peer_id,
                    transfer_id,
                    acknowledged: false,
                    pressed_keys: HashSet::new(),
                    pending_inputs: Vec::new(),
                });
                self.snapshot.active_peer = Some(peer_id);
                self.set_peer_status(peer_id, PeerStatus::SendingInput, None);
                let edge = self
                    .settings
                    .peer(peer_id)
                    .map(|peer| peer.edge.opposite())
                    .unwrap_or_default();
                self.send_control(
                    peer_id,
                    WireMessage::Enter {
                        session_id,
                        transfer_id,
                        edge,
                        position: 0.5,
                    },
                );
            }
            CaptureEvent::Input(input) => {
                let Some((active_peer, transfer_id, acknowledged)) =
                    self.control.as_ref().map(|control| {
                        (
                            control.active_peer,
                            control.transfer_id,
                            control.acknowledged,
                        )
                    })
                else {
                    return;
                };
                if active_peer != peer_id {
                    return;
                }
                let input = normalize_captured_input(input.into());
                if !acknowledged {
                    if let Some(control) = self.control.as_mut()
                        && control.pending_inputs.len() < 256
                    {
                        control.pending_inputs.push(input);
                    }
                    if let Some(connection) = self
                        .connection_key_for_peer(peer_id)
                        .and_then(|id| self.connections.get(&id))
                    {
                        self.send_control(
                            peer_id,
                            WireMessage::Enter {
                                session_id: connection.session_id,
                                transfer_id,
                                edge: self
                                    .settings
                                    .peer(peer_id)
                                    .map(|p| p.edge.opposite())
                                    .unwrap_or_default(),
                                position: 0.5,
                            },
                        );
                    }
                    return;
                }
                if let protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                    key,
                    state,
                    ..
                }) = input
                    && let Some(control) = self.control.as_mut()
                {
                    if state == 0 {
                        control.pressed_keys.remove(&key);
                    } else {
                        control.pressed_keys.insert(key);
                    }
                }
                self.send_input(peer_id, transfer_id, input);
            }
        }
    }

    fn send_input(&mut self, id: DeviceId, transfer_id: TransferId, event: protocol::InputEvent) {
        if matches!(event, protocol::InputEvent::Keyboard(_))
            || matches!(
                event,
                protocol::InputEvent::Pointer(protocol::PointerEvent::Button { .. })
            )
        {
            self.send_reliable_input(id, transfer_id, event);
            return;
        }
        let Some((session_id, udp_address)) = self
            .connection_key_for_peer(id)
            .and_then(|key| self.connections.get(&key))
            .map(|connection| (connection.session_id, connection.udp_address))
        else {
            return;
        };
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1);
        let Some(sender) = self.udp_sender.as_ref() else {
            return;
        };
        let datagram = InputDatagram::new(session_id, transfer_id, sequence, event);
        if let Ok(bytes) = protocol::encode_datagram(&datagram) {
            diagnostics::count(Counter::UdpQueued);
            diagnostics::pending(Gauge::UdpSend, 1);
            if sender.send(Queued::new((udp_address, bytes))).is_err() {
                diagnostics::pending(Gauge::UdpSend, -1);
                diagnostics::count(Counter::UdpSendErrors);
            }
        }
    }
}
