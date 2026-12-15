use super::*;
use crate::protocol::KeyboardEvent::{Key, Modifiers};
use crate::protocol::PointerEvent::Motion;

#[cfg(target_os = "macos")]
#[tokio::test]
async fn keyboard_only_handoff_deduplicates_both_transports_and_waits_for_buttons() {
    use crate::engine::{
        EmulationRequest, EmulationService, ReceivingState, WireMessage,
        session_tests::{inbound, test_engine},
    };
    use crate::protocol::{InputEvent, PointerEvent};
    use tokio::sync::mpsc;

    tokio::task::LocalSet::new()
        .run_until(async {
            let directory = tempfile::tempdir().unwrap();
            let id = DeviceId::new();
            let mut engine = test_engine(directory.path(), vec![]);
            engine.settings.approve(id);
            let (_client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session = engine.connections[&id].session_id;
            let tx = Channel::new(id, engine.settings.device_id, session);
            let (control, mut replies) = mpsc::channel(10);
            engine.connections.get_mut(&id).unwrap().control_tx = control;
            let (request_tx, mut requests) = mpsc::unbounded_channel();
            engine.emulation = Some(EmulationService {
                request_tx,
                terminate_tx: mpsc::unbounded_channel().0,
            });
            engine.receiving = Some(ReceivingState::new(id, 8, 7));
            engine.settings.bluetooth_keyboard = true;
            engine.sync_bluetooth();
            let key = |state| Key {
                time: 1,
                key: 30,
                state,
            };
            let press = tx.seal_key(8, 3, None, key(1)).unwrap();
            let repeat = tx.seal_key(8, 11, Some(3), key(2)).unwrap();
            let release = tx.seal_key(8, 14, Some(12), key(0)).unwrap();
            let tcp = |sequence, event| WireMessage::Input {
                session_id: session,
                transfer_id: 8,
                sequence,
                event,
            };
            engine
                .consume_bluetooth(id, session, tx.challenge(Feature::Mouse, 2))
                .await;
            engine.consume_bluetooth(id, session, press).await;
            assert!(replies.is_empty() && requests.is_empty());
            engine
                .consume_bluetooth(id, session, tx.challenge(Feature::Keyboard, 3))
                .await;
            assert!(matches!(
                replies.try_recv(),
                Ok(WireMessage::BluetoothReady { nonce: 3, .. })
            ));
            engine.sync_bluetooth();
            assert_eq!(engine.snapshot.bluetooth_mouse_status, "off");
            assert_eq!(engine.snapshot.bluetooth_keyboard_status, "connected");
            engine.consume_bluetooth(id, session, repeat).await;
            assert!(requests.is_empty());
            engine.consume_bluetooth(id, session, press).await;
            assert_eq!(requests.len(), 1);
            engine
                .handle_wire(id, tcp(3, InputEvent::Keyboard(key(1))))
                .await;
            engine
                .handle_wire(id, tcp(11, InputEvent::Keyboard(key(2))))
                .await;
            engine.consume_bluetooth(id, session, repeat).await;
            engine.consume_bluetooth(id, session, release).await;
            assert_eq!(requests.len(), 2);
            engine
                .handle_wire(
                    id,
                    tcp(
                        12,
                        InputEvent::Pointer(PointerEvent::Button {
                            time: 2,
                            button: 272,
                            state: 1,
                        }),
                    ),
                )
                .await;
            engine.consume_bluetooth(id, session, release).await;
            assert_eq!(requests.len(), 4);
            engine
                .handle_wire(id, tcp(14, InputEvent::Keyboard(key(0))))
                .await;
            for _ in 0..4 {
                assert!(matches!(
                    requests.try_recv(),
                    Ok(EmulationRequest::Consume(_, 7, _))
                ));
            }
            assert!(requests.is_empty());
        })
        .await;
}

#[test]
fn bluetooth_can_establish_idle_support_if_the_initial_udp_marker_arrives_late() {
    let mut receiver = Receiver::default();
    assert!(receiver.apply(2, 9, Total { x: 4., y: 0. }).is_some());
    assert!(receiver.note_idle());
    assert!(!receiver.udp(1, 0., 0.));
    assert!(!receiver.note_idle());
    let mut receiver = Receiver::default();
    assert!(receiver.udp(1, 0., 0.));
    assert!(receiver.note_idle());
    assert!(receiver.apply(2, 9, Total { x: 4., y: 0. }).is_some());
    assert!(!receiver.note_idle());
}

#[test]
fn each_feature_requires_its_own_confirmation_after_subscribing() {
    let status = Status::default();
    status.set(7);
    for (enabled, other) in [
        (Feature::Mouse, Feature::Keyboard),
        (Feature::Keyboard, Feature::Mouse),
    ] {
        status.confirm(enabled);
        assert_eq!(status.label(enabled), "connected");
        assert!(!status.ready(other));
        assert_eq!(status.label(other), "waitingForFeature");
        status.confirm(other);
        assert!(status.ready(enabled) && status.ready(other));
        status.set(1);
        assert!(!status.ready(enabled) && !status.ready(other));
    }
}

#[test]
fn keyboard_authentication_binds_each_event_to_the_previous_reliable_input() {
    let (a, b) = (DeviceId::new(), DeviceId::new());
    let tx = Channel::new(a, b, 777);
    let rx = Channel::new(b, a, 777);
    let mut challenge = tx.challenge(Feature::Keyboard, 19);
    assert_eq!(rx.verify(&challenge), Some((Feature::Keyboard, 19)));
    challenge[2] = b'B';
    assert!(rx.verify(&challenge).is_none());
    let key = |state| Key {
        time: 123,
        key: 42,
        state,
    };
    let mut previous = None;
    for (seq, event) in [
        (5, key(1)),
        (
            7,
            Modifiers {
                depressed: 4,
                latched: 64,
                locked: 8,
                group: 2,
            },
        ),
        (33, key(2)),
        (40, key(0)),
    ] {
        let frame = tx.seal_key(8, seq, previous, event).unwrap();
        assert_eq!(rx.open_key(8, previous, frame), Some((seq, event)));
        assert!(rx.open(8, frame).is_none());
        assert!(rx.open_key(9, previous, frame).is_none());
        assert!(rx.open_key(8, Some(seq - 1), frame).is_none());
        assert!(rx.open_key(8, Some(seq), frame).is_none());
        assert!(
            Channel::new(a, b, 778)
                .open_key(8, previous, frame)
                .is_none()
        );
        assert!(
            Channel::new(a, DeviceId::new(), 777)
                .open_key(8, previous, frame)
                .is_none()
        );
        for i in 0..frame.len() {
            let mut bad = frame;
            bad[i] ^= 1;
            assert!(rx.open_key(8, previous, bad).is_none());
        }
        previous = Some(seq);
    }
    let motion = tx.seal(8, 55, 0, Total::default()).unwrap();
    assert!(rx.open_key(8, previous, motion).is_none());
}

#[test]
fn frames_require_the_same_pair_session_transfer_and_authentication_tag() {
    let (a, b) = (DeviceId::new(), DeviceId::new());
    let sender = Channel::new(a, b, 777);
    let receiver = Channel::new(b, a, 777);
    assert_eq!(sender.service, receiver.service);
    let challenge = sender.challenge(Feature::Mouse, 12345);
    assert_eq!(receiver.verify(&challenge), Some((Feature::Mouse, 12345)));
    assert_eq!(Channel::new(b, a, 778).verify(&challenge), None);
    assert!(receiver.open(123, challenge).is_none());
    let point = Total { x: 19.25, y: -11.5 };
    let frame = sender.seal(123, 44, 31, point).unwrap();
    assert_eq!(receiver.open(123, frame), Some((44, 31, point)));
    assert_eq!(receiver.open(111, frame), None);
    assert_eq!(Channel::new(b, a, 778).open(123, frame), None);
    assert_eq!(Channel::new(DeviceId::new(), a, 777).open(123, frame), None);
    for i in 0..frame.len() {
        let mut bad = frame;
        bad[i] ^= 1;
        assert_eq!(receiver.open(123, bad), None);
    }
}

#[test]
fn a_bluetooth_checkpoint_covers_late_udp_and_fills_gaps_without_double_motion() {
    let mut r = Receiver::default();
    assert!(r.udp(1, 1.5, -1.0));
    let total = Total { x: 4.5, y: -2.0 };
    assert_eq!(
        r.apply(3, 10, total),
        Some(Motion {
            time: 10,
            dx: 3.,
            dy: -1.
        })
    );
    assert!(!r.udp(2, 1.5, -0.5));
    assert!(!r.udp(3, 1.5, -0.5));
    assert_eq!(r.apply(3, 10, total), None);
    assert!(r.udp(4, -2., 1.5));
    assert_eq!(r.apply(2, 6, Total::default()), None);
    assert_eq!(r.apply(4, 11, Total { x: 2.5, y: -0.5 }), None);
    assert!(r.udp(6, 1., 2.));
    assert_eq!(
        r.apply(6, 17, Total { x: 5.5, y: 1.5 }),
        Some(Motion {
            time: 17,
            dx: 2.,
            dy: 0.
        })
    );
    assert!(!r.udp(5, 2., 0.));
    assert_eq!(r.total, Total { x: 5.5, y: 1.5 });
}

#[test]
fn changing_the_winning_transport_preserves_displacement() {
    let mut receiver = Receiver::default();
    let mut sent = Total::default();
    let mut shown = Total::default();
    for seq in 1..=6000 {
        let dx = (seq % 11) as f64 * 0.25 - 1.1;
        let dy = (seq % 7) as f64 - 3.;
        sent.add(dx, dy);
        if seq % 32 <= 12 && receiver.udp(seq, dx, dy) {
            shown.add(dx, dy);
        }
        if seq % 4 == 0
            && let Some(Motion { dx, dy, .. }) = receiver.apply(seq, seq as u32, sent)
        {
            shown.add(dx, dy);
        }
        if seq % 32 > 12 && seq % 5 != 0 && receiver.udp(seq, dx, dy) {
            shown.add(dx, dy);
        }
    }
    assert!((shown.x - sent.x).abs() < 1e-8 && (shown.y - sent.y).abs() < 1e-8);
}
