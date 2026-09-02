impl Engine {
    async fn new(
        store: ConfigStore,
        settings: AppSettings,
        command_rx: Receiver<EngineCommand>,
    ) -> Self {
        let snapshot = EngineSnapshot::starting(settings.clone());
        let (event_tx, event_rx) = tokio_mpsc::channel(INPUT_QUEUE);
        let clipboard = ClipboardService::start(settings.clipboard_enabled).ok();
        let monitor_tx = start_monitor_worker();
        let mut engine = Self {
            store,
            settings,
            command_rx,
            snapshot,
            capture: None,
            emulation: None,
            clipboard,
            connections: HashMap::new(),
            pending: HashMap::new(),
            control: None,
            receiving: None,
            capture_handles: HashMap::new(),
            next_handle: 1,
            next_sequence: 1,
            event_rx,
            event_tx,
            udp_sender: None,
            monitor_tx,
            shutdown_reply: None,
            shutting_down: false,
        };
        engine.initialize_platform().await;
        engine.start_network().await;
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
                    self.emulation = Some(EmulationService::start(emulation));
                    self.snapshot.emulation_ready = true;
                }
                Err(error) => self.set_error(format!("input emulation unavailable: {error}")),
            }
        }
        if capture_started {
            self.rebuild_capture_barriers().await;
        }
    }

    async fn start_network(&mut self) {
        let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), self.settings.listen_port);
        match UdpSocket::bind(bind).await {
            Ok(socket) => {
                let socket = std::sync::Arc::new(socket);
                spawn_udp_receiver(socket.clone(), self.event_tx.clone());
                self.udp_sender = Some(spawn_udp_sender(socket.clone()));
            }
            Err(error) => {
                self.set_error(format!("cannot listen for input on {bind}: {error}"));
                return;
            }
        }
        match TcpListener::bind(bind).await {
            Ok(listener) => spawn_tcp_listener(listener, self.event_tx.clone()),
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
        let mut command_tick = interval(Duration::from_millis(30));
        command_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut heartbeat = interval(HEARTBEAT_INTERVAL);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut platform_retry = interval(PLATFORM_RETRY_INTERVAL);
        platform_retry.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                event = self.event_rx.recv() => {
                    if let Some(event) = event { self.handle_network(event).await; }
                }
                capture_event = next_capture(&mut self.capture) => {
                    if let Some(event) = capture_event { self.handle_capture(event).await; }
                }
                _ = command_tick.tick() => {
                    self.drain_commands().await;
                    self.drain_clipboard().await;
                    if self.shutting_down { break; }
                }
                _ = heartbeat.tick() => self.heartbeat().await,
                _ = platform_retry.tick() => self.initialize_platform().await,
            }
        }
        self.release_control().await;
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
                    reply,
                } => {
                    let result = self
                        .update_settings(
                            device_name,
                            listen_port,
                            clipboard_enabled,
                            clipboard_shortcuts,
                            windows_layout_switch,
                        )
                        .await;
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
