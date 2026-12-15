struct ConnectAttempt {
    task: tokio::task::AbortHandle,
    expedite: Option<oneshot::Sender<()>>,
}

impl ConnectAttempt {
    fn id(&self) -> tokio::task::Id {
        self.task.id()
    }

    fn abort(self) {
        self.task.abort();
    }

    fn expedite(&mut self) {
        if let Some(signal) = self.expedite.take() {
            let _ = signal.send(());
        }
    }
}

async fn wait_for_retry(delay: Duration, expedite: oneshot::Receiver<()>) {
    let start = tokio::time::Instant::now();
    tokio::select! {
        _ = tokio::time::sleep_until(start + delay) => (),
        Ok(()) = expedite => {
            tokio::time::sleep_until(start + delay.min(RECONNECT_MIN_DELAY)).await;
        }
    }
}

impl Engine {
    async fn heartbeat(&mut self) {
        self.network_tasks.retain(|task| !task.is_finished());
        let now = std::time::Instant::now();
        self.pending
            .retain(|_, pending| now.duration_since(pending.requested_at) < APPROVAL_TIMEOUT);
        let stale = self
            .connections
            .iter()
            .filter(|(_, connection)| now.duration_since(connection.last_seen) > PEER_STALE_AFTER)
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in stale {
            self.disconnect(id, "connection timed out".to_owned()).await;
        }
        let ids = self.connections.keys().copied().collect::<Vec<_>>();
        for id in ids {
            self.send_control(
                id,
                WireMessage::Ping {
                    nonce: rand::rng().random(),
                },
            );
        }
    }

    fn valid_session(&self, id: DeviceId, session_id: SessionId) -> bool {
        self.connections
            .get(&id)
            .is_some_and(|connection| connection.session_id == session_id)
    }

    fn connection_key_for_peer(&self, peer_id: DeviceId) -> Option<DeviceId> {
        if self.connections.contains_key(&peer_id) {
            return Some(peer_id);
        }
        let peer = self.settings.peer(peer_id)?;
        let address = normalize_address(&peer.address, self.settings.listen_port).ok()?;
        self.connections
            .iter()
            .find(|(_, connection)| !connection.outbound && connection.udp_address == address)
            .map(|(id, _)| *id)
    }

    fn login_connection(&self, id: DeviceId) -> bool {
        self.connection_key_for_peer(id)
            .and_then(|key| self.connections.get(&key))
            .is_some_and(|connection| connection.login_only)
    }

    fn desktop_connection(&self, id: DeviceId) -> Option<DeviceId> {
        self.connection_key_for_peer(id)
            .filter(|key| !self.connections[key].login_only)
    }

    fn peer_id_for_connection(&self, id: DeviceId) -> DeviceId {
        if self.settings.peer(id).is_some() {
            return id;
        }
        let Some(connection) = self.connections.get(&id) else {
            return id;
        };
        self.peer_at(connection.udp_address)
            .map(|peer| peer.id)
            .unwrap_or(id)
    }

    fn peer_at(&self, address: SocketAddr) -> Option<&PeerConfig> {
        self.settings
            .peers
            .iter()
            .find(|peer| normalize_address(&peer.address, self.settings.listen_port) == Ok(address))
    }

    fn spawn_connect(&mut self, peer: PeerConfig) {
        self.schedule_connect(peer, Duration::ZERO);
    }

    fn cancel_connect(&mut self, id: DeviceId) {
        if let Some(task) = self.connecting.remove(&id) {
            task.abort();
        }
    }

    fn schedule_connect(&mut self, peer: PeerConfig, delay: Duration) {
        let id = peer.id;
        if !peer.enabled || self.connecting.contains_key(&id) || self.network_error.is_some() {
            return;
        }
        let address = match normalize_address(&peer.address, self.settings.listen_port) {
            Ok(address) => address,
            Err(error) => {
                self.set_peer_status(id, PeerStatus::Error, Some(error));
                return;
            }
        };
        if delay.is_zero() {
            self.set_peer_status(id, PeerStatus::Connecting, None);
        }
        let settings = self.settings.clone();
        let tx = self.event_tx.clone();
        let (expedite, signal) = oneshot::channel();
        let task = tokio::task::spawn_local(async move {
            if !delay.is_zero() {
                wait_for_retry(delay, signal).await;
            }
            let result = connect_peer(peer, address, settings, tx.clone()).await;
            let _ = tx
                .send(NetworkEvent::ConnectResult(id, tokio::task::id(), result))
                .await;
        });
        self.connecting.insert(
            id,
            ConnectAttempt {
                task: task.abort_handle(),
                expedite: (!delay.is_zero()).then_some(expedite),
            },
        );
    }

    fn switch_monitor(&self, id: DeviceId, local: bool) {
        let id = self.peer_id_for_connection(id);
        let Some(peer) = self.settings.peer(id) else {
            return;
        };
        let (Some(monitor_id), Some(source)) = (
            peer.monitor_id.clone(),
            if local {
                peer.local_source
            } else {
                peer.remote_source
            },
        ) else {
            return;
        };
        let Ok(source) = u16::try_from(source) else {
            log::warn!("monitor input value is outside the supported range: {source}");
            return;
        };
        let _ = self.monitor_tx.send((monitor_id, source));
    }

    fn set_peer_status(&mut self, id: DeviceId, status: PeerStatus, error: Option<String>) {
        let id = self.peer_id_for_connection(id);
        let status = if matches!(status, PeerStatus::Connected | PeerStatus::SendingInput)
            && self.login_connection(id)
        {
            PeerStatus::SecureLogin
        } else {
            status
        };
        if let Some(peer) = self
            .snapshot
            .peers
            .iter_mut()
            .find(|peer| peer.config.id == id)
        {
            peer.status = status;
            peer.error = error;
        }
    }

    fn refresh_snapshot(&mut self) {
        let old = std::mem::take(&mut self.snapshot.peers)
            .into_iter()
            .map(|peer| (peer.config.id, peer))
            .collect::<HashMap<_, _>>();
        self.snapshot.settings = self.settings.clone();
        self.snapshot.recovery_notice = self.store.recovery_notice();
        self.snapshot.peers = self
            .settings
            .peers
            .iter()
            .cloned()
            .map(|config| {
                let mut peer = old
                    .get(&config.id)
                    .cloned()
                    .unwrap_or_else(|| config.clone().into());
                peer.config = config;
                if !peer.config.enabled {
                    peer.status = PeerStatus::Disabled;
                }
                peer
            })
            .collect();
        self.snapshot.pending_approvals = self
            .pending
            .iter()
            .map(|(&request_id, pending)| PendingApproval {
                request_id,
                device_id: pending.hello.device_id,
                device_name: pending.hello.device_name.clone(),
                address: pending.address.to_string(),
                requested_at_ms: pending.requested_at_ms,
            })
            .collect();
        self.snapshot
            .pending_approvals
            .sort_by_key(|pending| pending.requested_at_ms);
        let mut transfers = self.file_transfers.values().collect::<Vec<_>>();
        transfers.sort_by_key(|transfer| std::cmp::Reverse(transfer.order));
        self.snapshot.transfers = transfers
            .into_iter()
            .map(|transfer| transfer.snapshot.clone())
            .collect();
    }

    fn persist(&mut self, settings: &AppSettings) -> Result<(), String> {
        self.store.save(settings).map_err(|error| error.to_string())
    }

    fn set_error(&mut self, error: String) {
        log::error!("{error}");
        self.snapshot.last_error = Some(error);
    }
}
