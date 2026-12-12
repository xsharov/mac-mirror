impl Engine {
    fn unstarted(
        store: ConfigStore,
        settings: AppSettings,
        command_rx: Receiver<EngineCommand>,
        monitor_tx: Sender<(String, u16)>,
    ) -> Self {
        let snapshot = EngineSnapshot::starting(settings.clone());
        let (event_tx, event_rx) = tokio_mpsc::channel(INPUT_QUEUE);
        Self {
            store,
            settings,
            command_rx,
            snapshot,
            capture: None,
            emulation: None,
            clipboard: None,
            file_bridge: None,
            connections: HashMap::new(),
            connecting: HashMap::new(),
            file_transfers: HashMap::new(),
            next_file_transfer_order: 1,
            remote_clipboard_sequences: HashMap::new(),
            latest_clipboard_epoch: 0,
            clipboard_arbiter: ClipboardGenerationArbiter::default(),
            pending: HashMap::new(),
            control: None,
            receiving: None,
            capture_handles: HashMap::new(),
            next_handle: 1,
            next_sequence: 1,
            event_rx,
            event_tx,
            udp_sender: None,
            network_tasks: Vec::new(),
            monitor_tx,
            shutdown_reply: None,
            shutting_down: false,
        }
    }

    async fn new(
        store: ConfigStore,
        settings: AppSettings,
        command_rx: Receiver<EngineCommand>,
    ) -> Self {
        let mut engine = Self::unstarted(store, settings, command_rx, start_monitor_worker());
        let watched_queue = engine.event_tx.clone();
        diagnostics::observe_queue(Gauge::Network, move || {
            watched_queue.max_capacity() - watched_queue.capacity()
        });
        engine.clipboard = ClipboardService::start(engine.settings.clipboard_enabled).ok();
        engine.initialize_platform().await;
        engine.start_network().await;
        diagnostics::event(
            "engine.ready",
            serde_json::json!({
                "linear_mouse_movement":engine.settings.linear_mouse_movement,
                "clipboard_enabled":engine.settings.clipboard_enabled,
                "capture_ready":engine.capture.is_some(), "emulation_ready":engine.emulation.is_some(),
            }),
        );
        engine
    }

    async fn initialize_platform(&mut self) {
        let mut capture_started = false;
        if self.capture.is_none() {
            let capture_backend = platform_capture_backend();
            match InputCapture::new(capture_backend).await {
                Ok(capture) => {
                    self.capture = Some(CaptureService::start(capture));
                    self.snapshot.capture_ready = true;
                    capture_started = true;
                }
                Err(error) => self.set_error(format!("input capture unavailable: {error}")),
            }
        }
        if self.emulation.is_none() {
            let emulation_backend = platform_emulation_backend();
            match InputEmulation::new(emulation_backend).await {
                Ok(emulation) => {
                    match EmulationService::start(emulation, self.settings.linear_mouse_movement) {
                        Ok(service) => {
                            self.emulation = Some(service);
                            self.snapshot.emulation_ready = true;
                        }
                        Err(error) => {
                            self.set_error(format!("mouse emulation unavailable: {error}"))
                        }
                    }
                }
                Err(error) => self.set_error(format!("input emulation unavailable: {error}")),
            }
        }
        if capture_started {
            if self.snapshot.last_error.as_deref()
                == Some("input capture stopped; retrying the capture service")
            {
                self.snapshot.last_error = None;
            }
            diagnostics::event("capture.ready", serde_json::json!({}));
            self.rebuild_capture_barriers().await;
        }
    }

    async fn start_network(&mut self) {
        let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), self.settings.listen_port);
        match UdpSocket::bind(bind).await {
            Ok(socket) => {
                let socket = std::sync::Arc::new(socket);
                self.network_tasks
                    .push(spawn_udp_receiver(socket.clone(), self.event_tx.clone()));
                let (sender, task) = spawn_udp_sender(socket);
                self.udp_sender = Some(sender);
                self.network_tasks.push(task);
            }
            Err(error) => {
                self.set_error(format!("cannot listen for input on {bind}: {error}"));
                return;
            }
        }
        match TcpListener::bind(bind).await {
            Ok(listener) => self
                .network_tasks
                .push(spawn_tcp_listener(listener, self.event_tx.clone())),
            Err(error) => {
                self.set_error(format!("cannot listen for connections on {bind}: {error}"));
                return;
            }
        }
        for peer in self
            .settings
            .peers
            .clone()
            .into_iter()
            .filter(|peer| peer.enabled)
        {
            self.spawn_connect(peer);
        }
    }

    async fn run(&mut self) {
        let runtime_probe = tokio::task::spawn_local(async {
            let mut probe = interval(Duration::from_millis(10));
            probe.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                let scheduled = probe.tick().await;
                diagnostics::elapsed(
                    Timing::RuntimeLate,
                    tokio::time::Instant::now().saturating_duration_since(scheduled),
                );
            }
        });
        let mut command_tick = interval(Duration::from_millis(30));
        command_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut heartbeat = interval(HEARTBEAT_INTERVAL);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut platform_retry = interval(PLATFORM_RETRY_INTERVAL);
        platform_retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                event = self.event_rx.recv() => {
                    let _span = Span::new(Timing::EngineNetwork);
                    if let Some(event) = event { self.handle_network(event).await; }
                }
                capture_event = next_capture(&mut self.capture) => {
                    let _span = Span::new(Timing::EngineCapture);
                    match capture_event {
                        Some(event) => self.handle_capture(event).await,
                        None => {
                            diagnostics::event("capture.ended", serde_json::json!({}));
                            self.capture.take();
                            self.snapshot.capture_ready = false;
                            diagnostics::gauge(Gauge::Capture, 0);
                            self.release_control().await;
                            if let Some(receiving) = self.receiving.take() {
                                if let Some(connection) = self.connections.get(&receiving.device_id) {
                                    self.send_control(receiving.device_id, WireMessage::Leave {
                                        session_id: connection.session_id,
                                        transfer_id: receiving.transfer_id,
                                    });
                                }
                                self.destroy_receiving(receiving).await;
                            }
                            self.set_error("input capture stopped; retrying the capture service".to_owned());
                        }
                    }
                }
                _ = command_tick.tick() => {
                    { let _span = Span::new(Timing::Commands); self.drain_commands().await; }
                    { let _span = Span::new(Timing::Clipboard); self.drain_clipboard().await; }
                    { let _span = Span::new(Timing::FileBridge); self.drain_file_bridge().await; }
                    if self.shutting_down { break; }
                }
                _ = heartbeat.tick() => { let _span = Span::new(Timing::Heartbeat); self.heartbeat().await; }
                _ = platform_retry.tick() => { let _span = Span::new(Timing::Platform); self.initialize_platform().await; }
            }
        }
        runtime_probe.abort();
        self.release_control().await;
        if let Some(receiving) = self.receiving.take() {
            self.destroy_receiving(receiving).await;
        }
        for transfer in self.file_transfers.values() {
            transfer.cancellation.cancel();
        }
        if let Some(bridge) = self.file_bridge.take() {
            bridge.shutdown();
        }
        self.pending.clear();
        for (_, task) in self.connecting.drain() {
            task.abort();
        }
        self.connections.clear();
        self.udp_sender.take();
        for task in self.network_tasks.drain(..) {
            task.abort();
        }
        if let Some(emulation) = self.emulation.as_ref() {
            emulation.terminate().await;
        }
        if let Some(capture) = self.capture.as_ref() {
            let _ = capture.terminate().await;
        }
        if let Some(reply) = self.shutdown_reply.take() {
            let _ = reply.send(());
        }
    }

    async fn drain_commands(&mut self) {
        while let Ok(command) = self.command_rx.try_recv() {
            match command {
                EngineCommand::GetSnapshot(reply) => {
                    self.refresh_snapshot();
                    let _ = reply.send(self.snapshot.clone());
                }
                EngineCommand::AddPeer(peer, reply) => {
                    let result = self.add_peer(peer).await;
                    let _ = reply.send(result);
                }
                EngineCommand::UpdatePeer(peer, reply) => {
                    let result = self.update_peer(peer).await;
                    let _ = reply.send(result);
                }
                EngineCommand::RemovePeer(id, reply) => {
                    let result = self.remove_peer(id).await;
                    let _ = reply.send(result);
                }
                EngineCommand::Approve(id, reply) => {
                    let result = self.approve(id).await;
                    let _ = reply.send(result);
                }
                EngineCommand::Reject(id, reply) => {
                    let result = self.reject(id).await;
                    let _ = reply.send(result);
                }
                EngineCommand::UpdateSettings {
                    device_name,
                    listen_port,
                    clipboard_enabled,
                    clipboard_shortcuts,
                    windows_layout_switch,
                    linear_mouse_movement,
                    reply,
                } => {
                    let result = self
                        .update_settings(
                            device_name,
                            listen_port,
                            clipboard_enabled,
                            clipboard_shortcuts,
                            windows_layout_switch,
                            linear_mouse_movement,
                        )
                        .await;
                    let _ = reply.send(result);
                }
                EngineCommand::CancelFileTransfer(id, reply) => {
                    let result = self.cancel_file_transfer(&id);
                    let _ = reply.send(result);
                }
                EngineCommand::OpenFileShelf(id, reply) => {
                    let result = self.open_file_shelf(&id);
                    let _ = reply.send(result);
                }
                EngineCommand::AttachFileBridge(app, reply) => {
                    let result = self.attach_file_bridge(app);
                    let _ = reply.send(result);
                }
                EngineCommand::Release => self.release_control().await,
                EngineCommand::Shutdown => self.shutting_down = true,
                EngineCommand::ShutdownAndWait(reply) => {
                    self.shutdown_reply = Some(reply);
                    self.shutting_down = true;
                }
            }
        }
    }
}
