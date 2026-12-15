const CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PENDING_INPUTS: usize = 256;

impl ReceivingState {
    fn new(device_id: DeviceId, transfer_id: TransferId, return_handle: CaptureHandle) -> Self {
        Self {
            #[cfg(target_os = "macos")]
            _activity: mac_activity::InputActivity::begin(),
            device_id,
            transfer_id,
            return_handle,
            last_reliable_sequence: None,
            udp_timing: Default::default(),
            #[cfg(target_os = "macos")]
            bluetooth_motion: Default::default(),
            key_timing: Default::default(),
            pressed_buttons: HashSet::new(),
            layout_switch: Default::default(),
            shortcut_state: ClipboardShortcutState::default(),
            deferred_file_paste: None,
        }
    }
}

impl ControlState {
    fn queue_input(&mut self, input: protocol::InputEvent) -> bool {
        use protocol::{InputEvent::Pointer, PointerEvent::Motion};
        if let Pointer(Motion { time, dx, dy }) = input
            && let Some(Pointer(Motion {
                time: last_time,
                dx: last_dx,
                dy: last_dy,
            })) = self.pending_inputs.last_mut()
        {
            *last_time = time;
            *last_dx += dx;
            *last_dy += dy;
            return true;
        }
        if self.pending_inputs.len() >= MAX_PENDING_INPUTS {
            return false;
        }
        self.pending_inputs.push(input);
        true
    }
}

impl Engine {
    async fn begin_control(&mut self, peer_id: DeviceId) -> Result<(), String> {
        let session_id = self
            .connection_key_for_peer(peer_id)
            .and_then(|id| self.connections.get(&id))
            .map(|connection| connection.session_id)
            .ok_or_else(|| "the destination device is not connected".to_owned())?;
        if let Some(control) = self.control.as_ref() {
            if control.active_peer == peer_id {
                return Ok(());
            }
            self.release_control().await;
        }
        self.leave_receiving().await;
        let transfer_id = rand::rng().random();
        self.control = Some(ControlState {
            #[cfg(target_os = "macos")]
            _activity: mac_activity::InputActivity::begin(),
            active_peer: peer_id,
            transfer_id,
            requested_at: tokio::time::Instant::now(),
            acknowledged: false,
            motion_idle_at: None,
            #[cfg(windows)]
            bluetooth_total: Default::default(),
            #[cfg(windows)]
            last_reliable_sequence: None,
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
        Ok(())
    }

    async fn expire_unacknowledged_control(&mut self) {
        #[cfg(windows)]
        if let Some(control) = &self.control
            && !control.acknowledged
            && control.requested_at.elapsed() >= Duration::from_secs(1)
        {
            self.wake_peer(control.active_peer);
        }
        if self.control.as_ref().is_some_and(|control| {
            !control.acknowledged && control.requested_at.elapsed() >= CONTROL_ACK_TIMEOUT
        }) {
            self.release_control().await;
        }
    }

    async fn release_input(&mut self) {
        self.release_control().await;
        self.leave_receiving().await;
    }

    async fn leave_receiving(&mut self) {
        let Some(receiving) = self.receiving.take() else {
            return;
        };
        if let Some(connection) = self.connections.get(&receiving.device_id) {
            #[cfg(target_os = "macos")]
            self.publish_handoff(
                receiving.device_id,
                receiving.transfer_id,
                bluetooth::Handoff::Return,
            );
            self.send_control(
                receiving.device_id,
                WireMessage::Leave {
                    session_id: connection.session_id,
                    transfer_id: receiving.transfer_id,
                },
            );
        }
        self.destroy_receiving(receiving).await;
    }
}
