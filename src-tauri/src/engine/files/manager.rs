impl Engine {
    fn attach_file_bridge(&mut self, app: tauri::AppHandle) -> Result<(), String> {
        let edges = self
            .settings
            .peers
            .iter()
            .filter(|peer| peer.enabled && self.connection_key_for_peer(peer.id).is_some())
            .map(|peer| peer.edge)
            .collect::<Vec<_>>();
        let mut bridge = FileBridge::start(app, edges)?;
        self.clipboard_arbiter = ClipboardGenerationArbiter::default();
        bridge.scan_clipboard()?;
        let cleanup_cache = bridge
            .current_clipboard_observation()
            .is_ok_and(|observation| observation.kind != ClipboardContentKind::Files);
        self.file_bridge = Some(bridge);
        if cleanup_cache {
            self.cleanup_stale_file_clipboard_cache();
        }
        Ok(())
    }

    async fn drain_file_bridge(&mut self) {
        let mut events = Vec::new();
        if let Some(bridge) = self.file_bridge.as_mut() {
            loop {
                match bridge.try_recv() {
                    Ok(Some(event)) => events.push(event),
                    Ok(None) => break,
                    Err(error) => {
                        events.push(FileBridgeEvent::Failure(error));
                        break;
                    }
                }
            }
        }
        for event in events {
            match event {
                FileBridgeEvent::ClipboardPaths { generation, paths }
                    if self.settings.clipboard_enabled =>
                {
                    let current = self
                        .file_bridge
                        .as_ref()
                        .and_then(|bridge| bridge.current_clipboard_observation().ok());
                    if current.is_none_or(|observation| {
                        observation.generation != generation
                            || observation.kind != ClipboardContentKind::Files
                    }) || !self
                        .clipboard_arbiter
                        .observe(generation, ClipboardContentKind::Files)
                    {
                        continue;
                    }
                    self.note_local_clipboard_change();
                    self.supersede_outgoing_file_clipboards();
                    for peer_id in self.file_clipboard_targets() {
                        if let Err(error) = self.begin_outgoing_file_transfer(
                            peer_id,
                            paths.clone(),
                            FileTransferTrigger::Clipboard,
                        ) {
                            self.set_error(error);
                        }
                    }
                }
                FileBridgeEvent::DragStart { edge, paths } => {
                    let peer_id = self
                        .settings
                        .peers
                        .iter()
                        .find(|peer| peer.enabled && peer.edge == edge)
                        .map(|peer| peer.id);
                    if let Some(peer_id) = peer_id {
                        match self.begin_outgoing_file_transfer(
                            peer_id,
                            paths,
                            FileTransferTrigger::DragDrop,
                        ) {
                            Ok(transfer_id) => {
                                let latch = self
                                    .file_bridge
                                    .as_ref()
                                    .ok_or_else(|| "native file bridge is unavailable".to_owned())
                                    .and_then(|bridge| {
                                        bridge.arm_drag_release_latch(&transfer_id.to_string())
                                    });
                                if let Err(error) = latch {
                                    self.notify_file_failure(transfer_id, &error);
                                    self.fail_file_transfer(transfer_id, error);
                                    continue;
                                }
                                if let Err(error) = self.arm_file_drag_control(peer_id).await {
                                    self.notify_file_failure(transfer_id, &error);
                                    self.fail_file_transfer(transfer_id, error);
                                }
                            }
                            Err(error) => self.set_error(error),
                        }
                    }
                }
                FileBridgeEvent::RemoteDragDropped {
                    transfer_id,
                    destinations,
                } => {
                    self.handle_remote_file_drop(&transfer_id, destinations)
                        .await
                }
                FileBridgeEvent::RemoteDragCancelled { transfer_id } => {
                    if let Some(id) = self.file_transfer_id(&transfer_id) {
                        self.cancel_file_transfer_id(id, true);
                    }
                }
                FileBridgeEvent::RemoteDragFailed { transfer_id, error } => {
                    if let Some(id) = self.file_transfer_id(&transfer_id) {
                        let active = self
                            .file_transfers
                            .get(&id)
                            .is_some_and(|transfer| !is_terminal_status(transfer.snapshot.status));
                        if active {
                            self.notify_file_failure(id, &error);
                            self.fail_file_transfer(id, error);
                        }
                    }
                }
                FileBridgeEvent::Failure(error) => self.set_error(error),
                FileBridgeEvent::DragCancelled { edge } => {
                    let _ = edge;
                }
                FileBridgeEvent::DragButtonReleased { transfer_id } => {
                    self.handle_drag_button_released(&transfer_id);
                }
                FileBridgeEvent::ClipboardPaths { .. } => {}
            }
        }
    }

    async fn arm_file_drag_control(&mut self, peer_id: DeviceId) -> Result<(), String> {
        if self
            .control
            .as_ref()
            .is_some_and(|control| control.active_peer != peer_id)
        {
            self.release_control().await;
        }
        let session_id = self
            .connection_key_for_peer(peer_id)
            .and_then(|id| self.connections.get(&id))
            .map(|connection| connection.session_id)
            .ok_or_else(|| "the destination device is not connected".to_owned())?;
        let transfer_id = if let Some(control) = self.control.as_ref() {
            control.transfer_id
        } else {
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
            transfer_id
        };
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
        Ok(())
    }

    fn begin_outgoing_file_transfer(
        &mut self,
        peer_id: DeviceId,
        paths: Vec<PathBuf>,
        trigger: FileTransferTrigger,
    ) -> Result<FileTransferId, String> {
        let connection_id = self
            .connection_key_for_peer(peer_id)
            .ok_or_else(|| "the destination device is not connected".to_owned())?;
        let session_id = self.connections[&connection_id].session_id;
        let items = quick_offer_items(&paths)?;
        let binding = TransferBinding::random(session_id);
        let transfer_id = binding.transfer_id;
        let sequence = if trigger == FileTransferTrigger::Clipboard {
            let sequence = self.next_sequence;
            self.next_sequence = self.next_sequence.wrapping_add(1);
            Some(sequence)
        } else {
            None
        };
        let snapshot = self.new_file_transfer_snapshot(
            transfer_id,
            peer_id,
            FileTransferDirection::Outgoing,
            trigger,
            &items,
            if trigger == FileTransferTrigger::Clipboard {
                FileTransferStatus::Preparing
            } else {
                FileTransferStatus::WaitingForDrop
            },
        );
        let cancellation = CancellationToken::default();
        self.file_transfers.insert(
            transfer_id,
            ManagedFileTransfer {
                binding: binding.clone(),
                peer_id,
                snapshot,
                cancellation,
                clipboard_epoch: None,
                finalized: false,
                role: ManagedFileTransferRole::Outgoing {
                    paths: Some(paths),
                    preparing: false,
                    prepared: None,
                    accepted: false,
                    started: false,
                    attempts: 0,
                },
                order: self.next_file_transfer_order,
            },
        );
        self.next_file_transfer_order = self.next_file_transfer_order.wrapping_add(1);
        self.send_control(
            peer_id,
            WireMessage::FileOffer {
                binding,
                trigger: trigger.into(),
                sequence,
                items,
            },
        );
        if trigger == FileTransferTrigger::Clipboard {
            self.start_file_preparation(transfer_id);
        }
        self.prune_file_transfers();
        Ok(transfer_id)
    }

    async fn handle_file_offer(
        &mut self,
        connection_id: DeviceId,
        binding: TransferBinding,
        trigger: WireFileTransferTrigger,
        sequence: Option<u64>,
        items: Vec<FileOfferItem>,
    ) {
        let peer_id = self.peer_id_for_connection(connection_id);
        if !self.valid_session(connection_id, binding.session_id) {
            return;
        }
        if let Err(error) = validate_offer_items(&items) {
            self.reject_file_offer(peer_id, &binding, &error);
            return;
        }
        if self.file_transfers.contains_key(&binding.transfer_id) {
            return;
        }
        let trigger = FileTransferTrigger::from(trigger);
        if trigger == FileTransferTrigger::Clipboard && !self.settings.clipboard_enabled {
            self.reject_file_offer(peer_id, &binding, "clipboard sharing is disabled");
            return;
        }
        let pending_from_peer = self
            .file_transfers
            .values()
            .filter(|transfer| {
                transfer.peer_id == peer_id
                    && transfer.snapshot.direction == FileTransferDirection::Incoming
                    && !is_terminal_status(transfer.snapshot.status)
            })
            .count();
        if pending_from_peer >= 8 {
            self.reject_file_offer(peer_id, &binding, "too many pending file transfers");
            return;
        }
        let clipboard_epoch = match (trigger, sequence) {
            (FileTransferTrigger::Clipboard, Some(sequence)) => {
                let Some(epoch) =
                    self.accept_remote_clipboard_generation(peer_id, binding.session_id, sequence)
                else {
                    self.reject_file_offer(peer_id, &binding, "clipboard offer was superseded");
                    return;
                };
                Some(epoch)
            }
            (FileTransferTrigger::DragDrop, None) => None,
            _ => {
                self.reject_file_offer(peer_id, &binding, "invalid file offer sequence");
                return;
            }
        };
        let status = if trigger == FileTransferTrigger::Clipboard {
            FileTransferStatus::Connecting
        } else {
            FileTransferStatus::WaitingForDrop
        };
        let snapshot = self.new_file_transfer_snapshot(
            binding.transfer_id,
            peer_id,
            FileTransferDirection::Incoming,
            trigger,
            &items,
            status,
        );
        self.file_transfers.insert(
            binding.transfer_id,
            ManagedFileTransfer {
                binding: binding.clone(),
                peer_id,
                snapshot,
                cancellation: CancellationToken::default(),
                clipboard_epoch,
                finalized: false,
                role: ManagedFileTransferRole::Incoming {
                    items: items.clone(),
                    destination: None,
                    promises: Vec::new(),
                    native_drag_started: false,
                    started: false,
                    attempts: 0,
                },
                order: self.next_file_transfer_order,
            },
        );
        self.next_file_transfer_order = self.next_file_transfer_order.wrapping_add(1);
        if trigger == FileTransferTrigger::Clipboard {
            let destination = file_clipboard_destination(binding.transfer_id);
            self.accept_incoming_file_transfer(binding.transfer_id, destination)
                .await;
        } else if !self
            .file_bridge
            .as_ref()
            .is_some_and(FileBridge::supports_native_drag)
        {
            let error = "native file dragging is unavailable".to_owned();
            self.reject_file_offer(peer_id, &binding, &error);
            self.fail_file_transfer(binding.transfer_id, error);
        } else {
            self.start_waiting_remote_drag(peer_id).await;
        }
        self.prune_file_transfers();
    }

    async fn handle_file_accept(&mut self, peer_id: DeviceId, transfer_id: FileTransferId) {
        let peer_id = self.peer_id_for_connection(peer_id);
        let accepted = if let Some(transfer) = self.file_transfers.get_mut(&transfer_id)
            && transfer.peer_id == peer_id
            && !transfer.finalized
            && !is_terminal_status(transfer.snapshot.status)
            && let ManagedFileTransferRole::Outgoing {
                accepted, started, ..
            } = &mut transfer.role
            && outgoing_accept_is_allowed(
                transfer.finalized,
                transfer.snapshot.status,
                *accepted,
                *started,
            ) {
            *accepted = true;
            transfer.snapshot.status = FileTransferStatus::Preparing;
            true
        } else {
            false
        };
        if !accepted {
            return;
        }
        self.start_file_preparation(transfer_id);
        self.start_outgoing_file_transfer(transfer_id).await;
    }

    fn start_file_preparation(&mut self, transfer_id: FileTransferId) {
        let task = self
            .file_transfers
            .get_mut(&transfer_id)
            .and_then(|transfer| {
                if transfer.finalized || is_terminal_status(transfer.snapshot.status) {
                    return None;
                }
                let ManagedFileTransferRole::Outgoing {
                    paths,
                    preparing,
                    started,
                    ..
                } = &mut transfer.role
                else {
                    return None;
                };
                if *preparing || *started {
                    return None;
                }
                let paths = paths.take()?;
                *preparing = true;
                transfer.snapshot.status = FileTransferStatus::Preparing;
                Some((
                    transfer.binding.clone(),
                    paths,
                    transfer.cancellation.clone(),
                ))
            });
        let Some((binding, paths, cancellation)) = task else {
            return;
        };
        let event_tx = self.event_tx.clone();
        let progress_tx = event_tx.clone();
        if let Err(error) = crate::file_tasks::spawn(async move {
            let transfer_id = binding.transfer_id;
            let reporter = move |progress| {
                let _ = progress_tx.try_send(NetworkEvent::TransferProgress(progress));
            };
            let result =
                crate::file_transfer::prepare_transfer(binding, &paths, &cancellation, &reporter)
                    .await
                    .map_err(|error| error.to_string());
            let _ = event_tx
                .send(NetworkEvent::TransferPrepared(result, transfer_id))
                .await;
        }) {
            self.notify_file_failure(transfer_id, &error);
            self.fail_file_transfer(transfer_id, error);
        }
    }

    async fn start_waiting_remote_drag(&mut self, peer_id: DeviceId) {
        let receiving_handle = self.receiving.as_ref().and_then(|receiving| {
            (self.peer_id_for_connection(receiving.device_id) == peer_id)
                .then_some(receiving.return_handle)
        });
        let Some(receiving_handle) = receiving_handle else {
            return;
        };
        let candidate = self
            .file_transfers
            .iter()
            .filter(|(_, transfer)| {
                transfer.peer_id == peer_id
                    && transfer.snapshot.direction == FileTransferDirection::Incoming
                    && transfer.snapshot.trigger == FileTransferTrigger::DragDrop
                    && transfer.snapshot.status == FileTransferStatus::WaitingForDrop
            })
            .max_by_key(|(_, transfer)| transfer.order)
            .map(|(id, _)| *id);
        let Some(transfer_id) = candidate else {
            return;
        };
        let items = self
            .file_transfers
            .get_mut(&transfer_id)
            .and_then(|transfer| {
                let ManagedFileTransferRole::Incoming {
                    items,
                    native_drag_started,
                    ..
                } = &mut transfer.role
                else {
                    return None;
                };
                if *native_drag_started {
                    return None;
                }
                *native_drag_started = true;
                Some(items.clone())
            });
        let Some(items) = items else {
            return;
        };
        let needs_button_down = self
            .receiving
            .as_ref()
            .is_some_and(|receiving| !receiving.pressed_buttons.contains(&input_event::BTN_LEFT));
        if needs_button_down {
            if let Some(receiving) = self.receiving.as_mut() {
                receiving.pressed_buttons.insert(input_event::BTN_LEFT);
            }
            if let Some(emulation) = self.emulation.as_ref() {
                let _ = emulation.consume(
                    input_event::Event::Pointer(input_event::PointerEvent::Button {
                        time: 0,
                        button: input_event::BTN_LEFT,
                        state: 1,
                    }),
                    receiving_handle,
                );
            }
        }
        let active = self
            .file_transfers
            .get(&transfer_id)
            .is_some_and(|transfer| !is_terminal_status(transfer.snapshot.status));
        if !active {
            return;
        }
        let result = self
            .file_bridge
            .as_ref()
            .ok_or_else(|| "native file dragging is unavailable".to_owned())
            .and_then(|bridge| bridge.begin_drag(&transfer_id.to_string(), &items));
        if let Err(error) = result {
            self.notify_file_failure(transfer_id, &error);
            self.fail_file_transfer(transfer_id, error);
        }
    }

    fn release_remote_drag_button(&mut self, transfer_id: FileTransferId) {
        let Some(peer_id) = self.file_transfers.get(&transfer_id).and_then(|transfer| {
            (transfer.snapshot.trigger == FileTransferTrigger::DragDrop
                && transfer.snapshot.status == FileTransferStatus::WaitingForDrop
                && matches!(
                    transfer.role,
                    ManagedFileTransferRole::Incoming {
                        native_drag_started: true,
                        ..
                    }
                ))
            .then_some(transfer.peer_id)
        }) else {
            return;
        };
        let active = self
            .receiving
            .as_ref()
            .is_some_and(|receiving| self.peer_id_for_connection(receiving.device_id) == peer_id);
        if !active {
            return;
        }
        if let Some(receiving) = self.receiving.as_mut()
            && receiving.pressed_buttons.remove(&input_event::BTN_LEFT)
            && let Some(emulation) = self.emulation.as_ref()
        {
            let _ = emulation.consume(
                input_event::Event::Pointer(input_event::PointerEvent::Button {
                    time: 0,
                    button: input_event::BTN_LEFT,
                    state: 0,
                }),
                receiving.return_handle,
            );
        }
    }
}
