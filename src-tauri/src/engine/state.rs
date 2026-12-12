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
            .find(|(_, connection)| connection.address.ip() == address.ip())
            .map(|(id, _)| *id)
    }

    fn peer_id_for_connection(&self, id: DeviceId) -> DeviceId {
        if self.settings.peer(id).is_some() {
            return id;
        }
        let Some(connection) = self.connections.get(&id) else {
            return id;
        };
        self.settings
            .peers
            .iter()
            .find(|peer| {
                normalize_address(&peer.address, self.settings.listen_port)
                    .is_ok_and(|address| address.ip() == connection.address.ip())
            })
            .map(|peer| peer.id)
            .unwrap_or(id)
    }

    fn spawn_connect(&mut self, peer: PeerConfig) {
        self.set_peer_status(peer.id, PeerStatus::Connecting, None);
        let settings = self.settings.clone();
        let tx = self.event_tx.clone();
        let task = tokio::task::spawn_local(connect_peer(peer, settings, tx));
        self.network_tasks.push(task.abort_handle());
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
            .values()
            .map(|pending| PendingApproval {
                device_id: pending.hello.device_id,
                device_name: pending.hello.device_name.clone(),
                address: pending.address.to_string(),
                requested_at_ms: now_ms(),
            })
            .collect();
        let mut transfers = self.file_transfers.values().collect::<Vec<_>>();
        transfers.sort_by_key(|transfer| std::cmp::Reverse(transfer.order));
        self.snapshot.transfers = transfers
            .into_iter()
            .map(|transfer| transfer.snapshot.clone())
            .collect();
    }

    fn persist(&self, settings: &AppSettings) -> Result<(), String> {
        self.store
            .save(settings)
            .map_err(|error| error.to_string())
    }

    fn set_error(&mut self, error: String) {
        log::error!("{error}");
        self.snapshot.last_error = Some(error);
    }
}
