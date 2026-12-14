use super::*;
use crate::protocol::PointerEvent::Motion;

#[test]
fn frames_require_the_same_pair_session_transfer_and_authentication_tag() {
    let (a, b) = (DeviceId::new(), DeviceId::new());
    let sender = Channel::new(a, b, 777);
    let receiver = Channel::new(b, a, 777);
    assert_eq!(sender.service, receiver.service);
    let challenge = sender.challenge(12345);
    assert_eq!(receiver.verify(&challenge), Some(12345));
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
