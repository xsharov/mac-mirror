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
            network_error: None,
            platform_error: None,
            clipboard_error: None,
            capture: None,
            #[cfg(windows)]
            capture_priority_attempts_left: 0,
            #[cfg(target_os = "macos")]
            capture_displays: Vec::new(),
            emulation: None,
            #[cfg(target_os = "macos")]
            playback_tx: None,
            clipboard: None,
            file_bridge: None,
            connections: HashMap::new(),
            #[cfg(windows)]
            wake_targets: HashMap::new(),
            connecting: HashMap::new(),
            file_transfers: HashMap::new(),
            next_file_transfer_order: 1,
            remote_clipboard_sequences: HashMap::new(),
            latest_clipboard_epoch: 0,
            active_file_clipboard: None,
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
        engine.initialize_platform().await;
        engine.start_network().await;
        diagnostics::event(
            "engine.ready",
            serde_json::json!({
                "linear_mouse_movement":engine.settings.linear_mouse_movement,
                "predict_mouse_movement":engine.settings.predict_mouse_movement,
                "clipboard_enabled":engine.settings.clipboard_enabled,
                "capture_ready":engine.capture.is_some(), "emulation_ready":engine.emulation.is_some(),
            }),
        );
        engine
    }

    async fn initialize_platform(&mut self) {
        if self.settings.clipboard_enabled && self.clipboard.is_none() {
            match ClipboardService::start(true) {
                Ok(clipboard) => {
                    self.clipboard = Some(clipboard);
                    self.clipboard_error = None;
                }
                Err(error) => self.clipboard_error = Some(error.to_string()),
            }
        }
        #[cfg(target_os = "macos")]
        if self.control.is_none() && self.receiving.is_none() {
            let displays = macos_pointer::display_bounds();
            if !displays.is_empty() && displays != self.capture_displays {
                self.capture_displays = displays;
                if let Some(capture) = self.capture.take() {
                    diagnostics::event("capture.display_changed", serde_json::json!({}));
                    self.snapshot.capture_ready = false;
                    let _ = capture.terminate().await;
                }
            }
        }
        let mut capture_started = false;
        if self.capture.is_none() {
            let capture_backend = platform_capture_backend();
            match InputCapture::new(capture_backend).await {
                Ok(capture) => {
                    self.capture_handles.clear();
                    self.capture = Some(CaptureService::start(capture));
                    #[cfg(windows)]
                    {
                        self.capture_priority_attempts_left = 5;
                    }
                    self.snapshot.capture_ready = true;
                    capture_started = true;
                }
                Err(error) => {
                    self.platform_error = Some(format!("input capture unavailable: {error}"))
                }
            }
        }
        #[cfg(windows)]
        if self.capture.is_some() && self.capture_priority_attempts_left > 0 {
            if priority::configure_capture() {
                self.capture_priority_attempts_left = 0;
            } else {
                self.capture_priority_attempts_left -= 1;
                if self.capture_priority_attempts_left == 0 {
                    diagnostics::event("input.capture_priority_unavailable", serde_json::json!({}));
                }
            }
        }
        if self.emulation.is_none() {
            match EmulationService::start(
                platform_emulation_backend(),
                self.settings.linear_mouse_movement,
                #[cfg(target_os = "macos")]
                self.settings.predict_mouse_movement,
                #[cfg(target_os = "macos")]
                self.settings.windows_russian_layout,
                #[cfg(target_os = "macos")]
                self.event_tx.clone(),
            )
            .await
            {
                Ok(service) => {
                    self.emulation = Some(service);
                    self.snapshot.emulation_ready = true;
                }
                Err(error) => {
                    self.platform_error = Some(format!("input emulation unavailable: {error}"))
                }
            }
        }
        if self.capture.is_some() && self.emulation.is_some() {
            self.platform_error = None;
        }
        if capture_started {
            diagnostics::event("capture.ready", serde_json::json!({}));
            self.rebuild_capture_barriers().await;
        }
    }

    async fn start_network(&mut self) {
        if self.udp_sender.is_some() {
            return;
        }
        let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), self.settings.listen_port);
        let socket = match UdpSocket::bind(bind).await {
            Ok(socket) => Arc::new(socket),
            Err(error) => {
                self.network_error = Some(format!("cannot listen for input on {bind}: {error}"));
                return;
            }
        };
        let listener = match TcpListener::bind(bind).await {
            Ok(listener) => listener,
            Err(error) => {
                self.network_error =
                    Some(format!("cannot listen for connections on {bind}: {error}"));
                return;
            }
        };
        self.network_error = None;
        self.network_tasks
            .push(spawn_tcp_listener(listener, self.event_tx.clone()));
        self.network_tasks
            .push(spawn_udp_receiver(socket.clone(), self.event_tx.clone()));
        let (sender, task) = spawn_udp_sender(socket);
        self.udp_sender = Some(sender);
        self.network_tasks.push(task);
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
        #[cfg(windows)]
        let _media_keys = if self.settings.mirror_media_keys {
            match windows_media::MediaKeys::start(self.event_tx.clone()) {
                Ok(listener) => {
                    diagnostics::event("media.listener_ready", serde_json::json!({}));
                    Some(listener)
                }
                Err(error) => {
                    self.set_error(format!("Media keys unavailable: {error}"));
                    None
                }
            }
        } else {
            None
        };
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
            let idle = self
                .control
                .as_ref()
                .and_then(|control| control.motion_idle_at);
            tokio::select! {
                _ = motion_timing::wait_until(idle), if idle.is_some() => {
                    if let Some(control) = self.control.as_ref() {
                        self.send_input(control.active_peer, control.transfer_id, motion_timing::MOTION_IDLE);
                    }
                }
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
                            self.release_input().await;
                            self.platform_error = Some("input capture stopped; retrying the capture service".to_owned());
                        }
                    }
                }
                _ = command_tick.tick() => {
                    self.expire_unacknowledged_control().await;
                    { let _span = Span::new(Timing::Commands); self.drain_commands().await; }
                    { let _span = Span::new(Timing::Clipboard); self.drain_clipboard().await; }
                    { let _span = Span::new(Timing::FileBridge); self.drain_file_bridge().await; }
                    if self.shutting_down { break; }
                }
                _ = heartbeat.tick() => { let _span = Span::new(Timing::Heartbeat); self.heartbeat().await; }
                _ = platform_retry.tick() => {
                    let _span = Span::new(Timing::Platform);
                    self.initialize_platform().await;
                    self.start_network().await;
                }
            }
        }
        runtime_probe.abort();
        self.release_input().await;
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
    }

    async fn drain_commands(&mut self) {
        self.sync_bluetooth();
        while let Ok(command) = self.command_rx.try_recv() {
            match command {
                EngineCommand::GetSnapshot(reply) => {
                    self.refresh_snapshot();
                    let mut snapshot = self.snapshot.clone();
                    snapshot.last_error = self
                        .network_error
                        .clone()
                        .or_else(|| self.platform_error.clone())
                        .or_else(|| self.clipboard_error.clone())
                        .or(snapshot.last_error);
                    let _ = reply.send(snapshot);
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
                #[cfg(windows)]
                EngineCommand::SetLoginKey(id, key, reply) => {
                    let result = self.set_login_key(id, key).await;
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
                EngineCommand::UpdateSettings(request, reply) => {
                    let result = self.update_settings(request).await;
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
                EngineCommand::Release(reply) => {
                    self.release_input().await;
                    let _ = reply.send(());
                }
                EngineCommand::Shutdown => self.shutting_down = true,
            }
        }
    }
}
