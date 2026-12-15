use ring::hmac;

use super::{DeviceId, Engine, Feature};
use crate::protocol::TransferId;
#[cfg(windows)]
use crate::protocol::{SessionId, WireMessage};

pub(in crate::engine) type Feedback = [u8; 36];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::engine) enum Handoff {
    Ready,
    Return,
}

impl Handoff {
    fn message(self, transfer: TransferId) -> [u8; 12] {
        let mut bytes = [0; 12];
        bytes[..4].copy_from_slice(match self {
            Self::Ready => b"MMA1",
            Self::Return => b"MML1",
        });
        bytes[4..].copy_from_slice(&transfer.to_be_bytes());
        bytes
    }

    #[cfg(any(target_os = "macos", test))]
    fn sign(self, key: &hmac::Key, transfer: TransferId) -> Feedback {
        let input = self.message(transfer);
        let mut packet = [0; 36];
        packet[..4].copy_from_slice(&input[..4]);
        packet[4..].copy_from_slice(hmac::sign(key, &input).as_ref());
        packet
    }

    #[cfg(any(windows, test))]
    fn verify(key: &hmac::Key, transfer: TransferId, packet: Feedback) -> Option<Self> {
        let action = match &packet[..4] {
            b"MMA1" => Self::Ready,
            b"MML1" => Self::Return,
            _ => return None,
        };
        hmac::verify(key, &action.message(transfer), &packet[4..]).ok()?;
        Some(action)
    }
}

impl Engine {
    #[cfg(target_os = "macos")]
    pub(in crate::engine) fn publish_handoff(
        &self,
        id: DeviceId,
        transfer: TransferId,
        action: Handoff,
    ) {
        if self.settings.bluetooth_mouse
            && self.connections.len() == 1
            && let Some(link) = self
                .connections
                .get(&id)
                .and_then(|conn| conn.bluetooth.as_ref())
            && link.status.ready(Feature::Mouse)
        {
            link.radio
                .feedback(&action.sign(&link.channel.proof, transfer));
        }
    }

    #[cfg(windows)]
    pub(in crate::engine) async fn receive_handoff(
        &mut self,
        id: DeviceId,
        session_id: SessionId,
        packet: Feedback,
    ) {
        if !self.settings.bluetooth_mouse
            || self.connections.len() != 1
            || !self.valid_session(id, session_id)
        {
            return;
        }
        let Some(link) = self
            .connections
            .get(&id)
            .and_then(|conn| conn.bluetooth.as_ref())
        else {
            return;
        };
        let Some(control) = self.control.as_ref() else {
            return;
        };
        if !link.status.ready(Feature::Mouse)
            || self.connection_key_for_peer(control.active_peer) != Some(id)
        {
            return;
        }
        let transfer_id = control.transfer_id;
        let message = match Handoff::verify(&link.proof, transfer_id, packet) {
            Some(Handoff::Ready) if !control.acknowledged => WireMessage::Ack {
                session_id,
                transfer_id,
            },
            Some(Handoff::Return) => WireMessage::Leave {
                session_id,
                transfer_id,
            },
            _ => return,
        };
        crate::diagnostics::event(
            "bluetooth.handoff",
            serde_json::json!({"returning": matches!(message,WireMessage::Leave{..})}),
        );
        self.handle_wire(id, message).await;
    }
}

#[cfg(test)]
mod tests {
    use super::super::Channel;
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn early_bluetooth_return_releases_once_and_late_tcp_cannot_cancel_next_control() {
        use crate::engine::{
            NetworkEvent,
            session_tests::{inbound, test_engine},
        };
        tokio::task::LocalSet::new()
            .run_until(async {
                let directory = tempfile::tempdir().unwrap();
                let mut engine = test_engine(directory.path(), vec![]);
                let id = DeviceId::new();
                engine.settings.approve(id);
                engine.settings.bluetooth_mouse = true;
                let (_client, hello) = inbound(id, 4242).await;
                engine.handle_network(hello).await;
                engine.sync_bluetooth();
                let session_id = engine.connections[&id].session_id;
                let channel = Channel::new(id, engine.settings.device_id, session_id);
                engine.begin_control(id).await.unwrap();
                let transfer_id = engine.control.as_ref().unwrap().transfer_id;
                let feedback = |action: Handoff| {
                    NetworkEvent::BluetoothFeedback(
                        id,
                        session_id,
                        action.sign(&channel.proof, transfer_id),
                    )
                };
                engine.handle_network(feedback(Handoff::Ready)).await;
                assert!(!engine.control.as_ref().unwrap().acknowledged);
                let link = engine.connections[&id].bluetooth.as_ref().unwrap();
                link.status.confirm(Feature::Mouse);
                engine.handle_network(feedback(Handoff::Ready)).await;
                assert!(engine.control.as_ref().unwrap().acknowledged);
                let sequence = engine.next_sequence;
                engine
                    .handle_wire(
                        id,
                        WireMessage::Ack {
                            session_id,
                            transfer_id,
                        },
                    )
                    .await;
                assert_eq!(sequence, engine.next_sequence);
                engine.handle_network(feedback(Handoff::Return)).await;
                assert!(engine.control.is_none());
                engine.begin_control(id).await.unwrap();
                engine.handle_network(feedback(Handoff::Ready)).await;
                engine.handle_network(feedback(Handoff::Return)).await;
                engine
                    .handle_wire(
                        id,
                        WireMessage::Leave {
                            session_id,
                            transfer_id,
                        },
                    )
                    .await;
                assert!(!engine.control.as_ref().unwrap().acknowledged);
            })
            .await;
    }

    #[test]
    fn feedback_is_scoped_to_the_session_handoff_and_action() {
        let (a, b) = (DeviceId::new(), DeviceId::new());
        let tx = Channel::new(a, b, 777);
        let rx = Channel::new(b, a, 777);
        for action in [Handoff::Ready, Handoff::Return] {
            let frame = action.sign(&tx.proof, 42);
            assert_eq!(Handoff::verify(&rx.proof, 42, frame), Some(action));
            assert_eq!(Handoff::verify(&rx.proof, 43, frame), None);
            assert_eq!(
                Handoff::verify(&Channel::new(b, a, 778).proof, 42, frame),
                None
            );
            for i in 0..frame.len() {
                let mut bad = frame;
                bad[i] ^= 1;
                assert_eq!(Handoff::verify(&rx.proof, 42, bad), None);
            }
            let mut swapped = frame;
            swapped[2] = if action == Handoff::Ready { b'L' } else { b'A' };
            assert_eq!(Handoff::verify(&rx.proof, 42, swapped), None);
        }
    }
}
