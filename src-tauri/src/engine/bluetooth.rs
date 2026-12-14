use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

use super::{DeviceId, Engine, SessionId};
use crate::protocol::PointerEvent;

#[cfg(target_os = "macos")]
mod macos;
mod packet;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos::Radio;
#[cfg(windows)]
use windows::Radio;

use packet::Channel;
#[cfg(target_os = "macos")]
pub(super) use packet::Packet;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Total {
    x: f64,
    y: f64,
}

impl Total {
    pub(super) fn add(&mut self, dx: f64, dy: f64) {
        self.x += dx;
        self.y += dy;
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
pub(super) struct Receiver {
    total: Total,
    newest: Option<u64>,
    covered: Option<u64>,
}

#[cfg(any(target_os = "macos", test))]
impl Receiver {
    pub(super) fn udp(&mut self, seq: u64, dx: f64, dy: f64) -> bool {
        if self.covered.is_some_and(|last| seq <= last) {
            return false;
        }
        self.newest = Some(self.newest.map_or(seq, |last| last.max(seq)));
        self.total.add(dx, dy);
        true
    }

    fn apply(&mut self, seq: u64, time: u32, total: Total) -> Option<PointerEvent> {
        if self.covered.is_some_and(|last| seq <= last)
            || self.newest.is_some_and(|last| seq < last)
        {
            return None;
        }
        let dx = total.x - self.total.x;
        let dy = total.y - self.total.y;
        if !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        let repeated = self.newest == Some(seq);
        self.newest = Some(seq);
        self.covered = Some(seq);
        self.total = total;
        if dx == 0.0 && dy == 0.0 && (time != 0 || repeated) {
            return None;
        }
        Some(PointerEvent::Motion { time, dx, dy })
    }
}

#[derive(Clone, Default)]
struct Status(Arc<AtomicU8>);

impl Status {
    const CONNECTED: u8 = 2;

    fn set(&self, value: u8) {
        self.0.store(value, Ordering::Relaxed);
    }

    fn label(&self) -> &'static str {
        match self.0.load(Ordering::Relaxed) {
            0 => "starting",
            1 => "waiting",
            Self::CONNECTED => "connected",
            3 => "permission",
            4 => "poweredOff",
            5 => "packetSize",
            7 => "verifying",
            _ => "unavailable",
        }
    }
}

pub(super) struct Link {
    status: Status,
    #[cfg(target_os = "macos")]
    channel: Channel,
    #[cfg(target_os = "macos")]
    _radio: Radio,
    #[cfg(windows)]
    radio: Radio,
}

#[cfg(windows)]
impl Link {
    pub(super) fn confirm(&self, nonce: u64) {
        self.radio.confirm(nonce);
    }
}

impl Engine {
    pub(super) fn sync_bluetooth(&mut self) {
        let previous = self.snapshot.bluetooth_mouse_status;
        self.refresh_bluetooth();
        if previous != self.snapshot.bluetooth_mouse_status {
            super::diagnostics::event(
                "bluetooth.state",
                serde_json::json!({"state":self.snapshot.bluetooth_mouse_status}),
            );
        }
    }

    fn refresh_bluetooth(&mut self) {
        let status = if !self.settings.bluetooth_mouse {
            "off"
        } else if self.connections.is_empty() {
            "waitingForPeer"
        } else if self.connections.len() > 1 {
            "multiplePeers"
        } else {
            let connection = self.connections.values_mut().next().unwrap();
            if connection.bluetooth.is_none() {
                let channel = Channel::new(
                    self.settings.device_id,
                    connection.remote_device_id,
                    connection.session_id,
                );
                let status = Status::default();
                #[cfg(windows)]
                let radio = Radio::start(channel, status.clone());
                #[cfg(target_os = "macos")]
                let radio = Radio::start(
                    channel.service,
                    status.clone(),
                    self.event_tx.clone(),
                    connection.key_id,
                    connection.session_id,
                );
                connection.bluetooth = Some(Link {
                    status,
                    #[cfg(target_os = "macos")]
                    channel,
                    #[cfg(target_os = "macos")]
                    _radio: radio,
                    #[cfg(windows)]
                    radio,
                });
            }
            self.snapshot.bluetooth_mouse_status =
                connection.bluetooth.as_ref().unwrap().status.label();
            return;
        };
        if self.snapshot.bluetooth_mouse_status != status {
            for connection in self.connections.values_mut() {
                connection.bluetooth = None;
            }
            self.snapshot.bluetooth_mouse_status = status;
        }
    }

    #[cfg(windows)]
    pub(super) fn publish_motion(
        &mut self,
        id: DeviceId,
        transfer: u64,
        sequence: u64,
        event: crate::protocol::InputEvent,
    ) {
        let crate::protocol::InputEvent::Pointer(PointerEvent::Motion { time, dx, dy }) = event
        else {
            return;
        };
        let Some(control) = self
            .control
            .as_mut()
            .filter(|c| c.transfer_id == transfer && c.active_peer == id)
        else {
            return;
        };
        control.bluetooth_total.add(dx, dy);
        let total = control.bluetooth_total;
        if self.connections.len() == 1
            && let Some(link) = self
                .connection_key_for_peer(id)
                .and_then(|key| self.connections.get(&key))
                .and_then(|conn| conn.bluetooth.as_ref())
            && link.status.0.load(Ordering::Acquire) == Status::CONNECTED
        {
            link.radio.publish(transfer, sequence, time, total);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn consume_bluetooth(&mut self, id: DeviceId, session: SessionId, packet: Packet) {
        if self.connections.len() != 1 || !self.valid_session(id, session) {
            return;
        }
        let Some(link) = self
            .connections
            .get(&id)
            .and_then(|conn| conn.bluetooth.as_ref())
        else {
            return;
        };
        if let Some(nonce) = link.channel.verify(&packet) {
            link.status.set(Status::CONNECTED);
            self.send_control(
                id,
                super::WireMessage::BluetoothReady {
                    session_id: session,
                    nonce,
                },
            );
            return;
        }
        let Some(receiving) = self.receiving.as_mut().filter(|r| r.device_id == id) else {
            return;
        };
        let Some((seq, time, total)) = link.channel.open(receiving.transfer_id, packet) else {
            return;
        };
        super::diagnostics::count(super::Counter::BluetoothReceived);
        let Some(motion) = receiving.bluetooth_motion.apply(seq, time, total) else {
            return;
        };
        let handle = receiving.return_handle;
        if let Some(emulation) = self.emulation.as_ref() {
            let event = crate::protocol::InputEvent::Pointer(motion);
            match emulation.consume(event.into(), handle) {
                Ok(()) => super::diagnostics::count(super::Counter::BluetoothApplied),
                Err(error) => self.set_error(error),
            }
        }
    }
}

#[cfg(test)]
mod tests;
