use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

use super::{DeviceId, Engine, SessionId};
use crate::protocol::PointerEvent;

mod handoff;
#[cfg(windows)]
pub(super) use handoff::Feedback;
#[cfg(target_os = "macos")]
pub(super) use handoff::Handoff;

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
    idle_seen: bool,
}

#[cfg(any(target_os = "macos", test))]
impl Receiver {
    pub(super) fn note_idle(&mut self) -> bool {
        !std::mem::replace(&mut self.idle_seen, true)
    }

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Feature {
    Mouse = 16,
    Keyboard = 32,
}

impl Feature {
    fn enabled(self, settings: &crate::model::AppSettings) -> bool {
        match self {
            Self::Mouse => settings.bluetooth_mouse,
            Self::Keyboard => settings.bluetooth_keyboard,
        }
    }
}

#[derive(Clone, Default)]
struct Status(Arc<AtomicU8>);

impl Status {
    fn set(&self, value: u8) {
        self.0.store(value, Ordering::Release);
    }

    fn confirm(&self, feature: Feature) {
        self.0.fetch_or(feature as u8, Ordering::AcqRel);
    }

    fn ready(&self, feature: Feature) -> bool {
        self.0.load(Ordering::Acquire) & feature as u8 != 0
    }

    fn label(&self, feature: Feature) -> &'static str {
        if self.ready(feature) {
            return "connected";
        }
        match self.0.load(Ordering::Acquire) {
            0 => "starting",
            1 => "waiting",
            3 => "permission",
            4 => "poweredOff",
            5 => "packetSize",
            7 => "verifying",
            16.. => "waitingForFeature",
            _ => "unavailable",
        }
    }
}

pub(super) struct Link {
    status: Status,
    #[cfg(target_os = "macos")]
    channel: Channel,
    radio: Radio,
    #[cfg(windows)]
    proof: ring::hmac::Key,
}

#[cfg(windows)]
impl Link {
    pub(super) fn confirm(&self, nonce: u64) {
        self.radio.confirm(nonce);
    }
}

impl Engine {
    pub(super) fn sync_bluetooth(&mut self) {
        let (mouse, keyboard) = self.bluetooth_statuses();
        if mouse != self.snapshot.bluetooth_mouse_status
            || keyboard != self.snapshot.bluetooth_keyboard_status
        {
            self.snapshot.bluetooth_mouse_status = mouse;
            self.snapshot.bluetooth_keyboard_status = keyboard;
            super::diagnostics::event(
                "bluetooth.state",
                serde_json::json!({"state":mouse,"keyboard":keyboard}),
            );
        }
    }

    fn bluetooth_statuses(&mut self) -> (&'static str, &'static str) {
        let mouse = self.settings.bluetooth_mouse;
        let keyboard = self.settings.bluetooth_keyboard;
        let status = if !mouse && !keyboard {
            "off"
        } else if self
            .connections
            .values()
            .all(|connection| connection.login_only)
        {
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
                let proof = channel.proof.clone();
                #[cfg(windows)]
                let radio = Radio::start(
                    channel,
                    status.clone(),
                    mouse,
                    keyboard,
                    windows::ReplyPath {
                        sender: self.event_tx.clone(),
                        id: connection.key_id,
                        session_id: connection.session_id,
                    },
                );
                #[cfg(target_os = "macos")]
                let radio = Radio::start(
                    channel.service,
                    status.clone(),
                    self.event_tx.clone(),
                    connection.key_id,
                    connection.session_id,
                );
                connection.bluetooth = Some(Box::new(Link {
                    status,
                    #[cfg(target_os = "macos")]
                    channel,
                    #[cfg(windows)]
                    proof,
                    radio,
                }));
            }
            let link = connection.bluetooth.as_ref().unwrap();
            let label = |feature: Feature| {
                if feature.enabled(&self.settings) {
                    link.status.label(feature)
                } else {
                    "off"
                }
            };
            return (label(Feature::Mouse), label(Feature::Keyboard));
        };
        for connection in self.connections.values_mut() {
            connection.bluetooth = None;
        }
        (
            if mouse { status } else { "off" },
            if keyboard { status } else { "off" },
        )
    }

    #[cfg(windows)]
    fn bluetooth_sender(&self, id: DeviceId, feature: Feature) -> Option<&Radio> {
        if self.connections.len() != 1 {
            return None;
        }
        let connection = self.connections.get(&self.connection_key_for_peer(id)?)?;
        let link = connection.bluetooth.as_ref()?;
        (!connection.control_failed.get() && link.status.ready(feature)).then_some(&link.radio)
    }

    #[cfg(windows)]
    pub(super) fn publish_key(
        &self,
        id: DeviceId,
        transfer: u64,
        sequence: u64,
        previous: Option<u64>,
        key: crate::protocol::KeyboardEvent,
    ) {
        if let Some(radio) = self.bluetooth_sender(id, Feature::Keyboard) {
            radio.publish_key(transfer, sequence, previous, key);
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
        if let Some(radio) = self.bluetooth_sender(id, Feature::Mouse) {
            radio.publish(transfer, sequence, time, total);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) async fn consume_bluetooth(
        &mut self,
        id: DeviceId,
        session: SessionId,
        packet: Packet,
    ) {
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
        if let Some((feature, nonce)) = link.channel.verify(&packet) {
            if !feature.enabled(&self.settings) {
                return;
            }
            link.status.confirm(feature);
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
        let transfer = receiving.transfer_id;
        if self.settings.bluetooth_keyboard
            && link.status.ready(Feature::Keyboard)
            && let Some((seq, key)) =
                link.channel
                    .open_key(transfer, receiving.last_reliable_sequence, packet)
        {
            super::diagnostics::count(super::Counter::BluetoothKeysFirst);
            self.consume_input(
                id,
                transfer,
                seq,
                crate::protocol::InputEvent::Keyboard(key),
                None,
            )
            .await;
            return;
        }
        if !self.settings.bluetooth_mouse || !link.status.ready(Feature::Mouse) {
            return;
        }
        let Some((seq, time, total)) = link.channel.open(transfer, packet) else {
            return;
        };
        super::diagnostics::count(super::Counter::BluetoothReceived);
        let Some(motion) = receiving.bluetooth_motion.apply(seq, time, total) else {
            return;
        };
        let handle = receiving.return_handle;
        if let Some(emulation) = self.emulation.as_ref() {
            let event = crate::protocol::InputEvent::Pointer(motion);
            if receiving.bluetooth_motion.note_idle()
                && event != super::motion_timing::MOTION_IDLE
                && let Err(error) =
                    emulation.consume(super::motion_timing::MOTION_IDLE.into(), handle)
            {
                self.set_error(error);
                return;
            }
            match emulation.consume(event.into(), handle) {
                Ok(()) => super::diagnostics::count(super::Counter::BluetoothApplied),
                Err(error) => self.set_error(error),
            }
        }
    }
}

#[cfg(test)]
mod tests;
