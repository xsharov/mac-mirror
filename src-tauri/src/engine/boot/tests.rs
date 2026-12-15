use super::{
    super::{
        CONNECT_TIMEOUT, ConnectError, PeerConfig, PeerStatus, WireMessage,
        session_tests::test_engine,
    },
    channel::{Channel, Packet, pairing_key},
    client,
    receiver::{self, Target},
};
use crate::{
    model::{DeviceId, Edge},
    protocol::{self, InputEvent, KeyboardEvent, PointerEvent},
};
use std::net::SocketAddr;
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::{LocalSet, spawn_local},
    time::timeout,
};

struct FakeInput(mpsc::UnboundedSender<Option<InputEvent>>);

impl Target for FakeInput {
    fn enter(&mut self, _: Edge) {}
    fn input(&mut self, event: InputEvent) -> Result<bool, String> {
        self.0.send(Some(event)).unwrap();
        Ok(matches!(event, InputEvent::Pointer(PointerEvent::Motion { dx, .. }) if dx < 0.))
    }
    fn release(&mut self) {
        let _ = self.0.send(None);
    }
}

async fn hello(address: SocketAddr) -> TcpStream {
    let mut socket = TcpStream::connect(address).await.unwrap();
    let hello = WireMessage::hello(DeviceId::new(), "Windows", 4242);
    protocol::write_handshake_frame(&mut socket, &hello)
        .await
        .unwrap();
    let reply = timeout(CONNECT_TIMEOUT, protocol::read_peer_handshake(&mut socket))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(reply.message, WireMessage::AwaitingApproval));
    assert!(reply.awaiting_login && !reply.accepts_media_keys);
    socket
}

#[test]
fn pairing_code_has_a_fixed_size_and_ignores_grouping() {
    assert!(pairing_key("1234").is_err());
    assert!(pairing_key(&"g".repeat(32)).is_err());
    assert_eq!(
        pairing_key(&"a".repeat(32)),
        pairing_key("AAAA-AAAA AAAA-AAAA AAAA-AAAA AAAA-AAAA")
    );
}

#[tokio::test]
async fn encrypted_frames_detect_replay_and_modification() {
    let (mut a, mut b) = tokio::io::duplex(512);
    let (tx, rx) = tokio::join!(
        Channel::handshake(&mut a, &[1; 32], true),
        Channel::handshake(&mut b, &[1; 32], false)
    );
    let (tx, rx) = (tx.unwrap(), rx.unwrap());
    let mut frame = vec![];
    tx.send(&mut frame, Packet::Ping(7)).await.unwrap();
    assert!(rx.read(&mut frame.as_slice()).await.unwrap() == Packet::Ping(7));
    assert!(rx.read(&mut frame.as_slice()).await.is_err());
    frame.clear();
    tx.send(&mut frame, Packet::Ping(8)).await.unwrap();
    frame[0] ^= 1;
    assert!(rx.read(&mut frame.as_slice()).await.is_err());
}

#[tokio::test]
async fn unpaired_clients_and_plaintext_never_reach_the_input_target() {
    LocalSet::new()
        .run_until(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let _service = spawn_local(receiver::serve(listener, [1; 32], move || {
                Some(FakeInput(tx.clone()))
            }));
            let mut socket = hello(address).await;
            assert!(
                timeout(
                    CONNECT_TIMEOUT,
                    Channel::handshake(&mut socket, &[2; 32], true)
                )
                .await
                .unwrap()
                .is_err()
            );
            let mut socket = TcpStream::connect(address).await.unwrap();
            let transfer = WireMessage::TransferHello {
                binding: crate::file_transfer::TransferBinding::random(3),
            };
            protocol::write_frame(&mut socket, &transfer).await.unwrap();
            let mut buf = [0];
            let read = timeout(CONNECT_TIMEOUT, socket.read(&mut buf))
                .await
                .unwrap();
            assert!(matches!(read, Ok(0) | Err(_)));
            assert!(rx.try_recv().is_err());
            assert!(
                client::outgoing_packet(WireMessage::Clipboard {
                    session_id: 1,
                    sequence: 2,
                    payload: protocol::ClipboardPayload::Text("private".into())
                })
                .is_none()
            );
        })
        .await;
}

#[tokio::test]
async fn paired_pc_sends_mouse_and_keys_only_after_ack_and_releases_at_edge() {
    LocalSet::new()
        .run_until(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let service = spawn_local(receiver::serve(listener, [3; 32], move || {
                Some(FakeInput(tx.clone()))
            }));
            let directory = tempfile::tempdir().unwrap();
            let peer = PeerConfig::new(address.to_string(), Edge::Right);
            let id = peer.id;
            let mut engine = test_engine(&directory.path().join("config.json"), vec![peer]);
            #[cfg(windows)]
            {
                engine.set_login_key(id, Some([3; 32])).await.unwrap();
                let connected = timeout(CONNECT_TIMEOUT, engine.event_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                engine.handle_network(connected).await;
            }
            #[cfg(not(windows))]
            {
                let connection = client::connect(
                    hello(address).await,
                    id,
                    address,
                    engine.event_tx.clone(),
                    [3; 32],
                )
                .await
                .ok()
                .unwrap();
                engine.install_connection(connection).await;
            }
            assert_eq!(engine.snapshot.peers[0].status, PeerStatus::SecureLogin);
            assert!(engine.file_clipboard_targets().is_empty());
            assert!(engine.desktop_connection(id).is_none());
            assert!(matches!(
                client::connect(
                    hello(address).await,
                    id,
                    address,
                    engine.event_tx.clone(),
                    [3; 32]
                )
                .await,
                Err(ConnectError::Failed(_))
            ));
            engine.settings.bluetooth_keyboard = true;
            engine.sync_bluetooth();
            assert!(engine.connections[&id].bluetooth.is_none());
            engine.begin_control(id).await.unwrap();
            let ack = timeout(CONNECT_TIMEOUT, engine.event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            engine.handle_network(ack).await;
            assert!(engine.control.as_ref().unwrap().acknowledged);
            let transfer = engine.control.as_ref().unwrap().transfer_id;
            assert_eq!(rx.recv().await, Some(None));
            #[cfg(windows)]
            assert_eq!(
                rx.recv().await,
                Some(Some(super::super::motion_timing::MOTION_IDLE))
            );
            for event in [
                InputEvent::Pointer(PointerEvent::Motion {
                    dx: 4.,
                    dy: 2.,
                    time: 0,
                }),
                InputEvent::Keyboard(KeyboardEvent::Key {
                    key: 30,
                    state: 1,
                    time: 0,
                }),
                InputEvent::Pointer(PointerEvent::Motion {
                    dx: -4.,
                    dy: 0.,
                    time: 0,
                }),
            ] {
                engine.send_input(id, transfer, event);
                assert_eq!(
                    timeout(CONNECT_TIMEOUT, rx.recv()).await.unwrap(),
                    Some(Some(event))
                );
            }
            let leave = timeout(CONNECT_TIMEOUT, engine.event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            engine.handle_network(leave).await;
            assert!(engine.control.is_none());
            assert_eq!(rx.recv().await, Some(None));
            assert_eq!(engine.snapshot.peers[0].status, PeerStatus::SecureLogin);
            service.abort();
            let end = timeout(CONNECT_TIMEOUT, engine.event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            engine.handle_network(end).await;
            assert!(engine.connections.is_empty() && engine.connecting.contains_key(&id));
            #[cfg(windows)]
            {
                assert!(crate::startup::has_login_pairing(id).unwrap());
                engine.remove_peer(id).await.unwrap();
                assert!(!crate::startup::has_login_pairing(id).unwrap());
            }
        })
        .await;
}

#[tokio::test]
async fn unpaired_pc_retries_a_normal_connection_after_login() {
    LocalSet::new()
        .run_until(async {
            let directory = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let peer = PeerConfig::new(address.to_string(), Edge::Right);
            let id = peer.id;
            let mut engine = test_engine(&directory.path().join("config.json"), vec![peer.clone()]);
            engine.spawn_connect(peer);
            let (mut stream, _) = listener.accept().await.unwrap();
            protocol::read_handshake_frame(&mut stream).await.unwrap();
            protocol::write_awaiting_login(&mut stream).await.unwrap();
            let event = timeout(CONNECT_TIMEOUT, engine.event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            engine.handle_network(event).await;
            assert_eq!(
                engine.snapshot.peers[0].status,
                PeerStatus::AwaitingLogin,
                "{:?}",
                engine.snapshot.peers[0].error
            );
            assert!(engine.connections.is_empty() && engine.connecting.contains_key(&id));
            assert!(engine.begin_control(id).await.is_err());
            engine.connecting.get_mut(&id).unwrap().expedite();
            let (mut stream, _) = timeout(CONNECT_TIMEOUT, listener.accept())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                protocol::read_handshake_frame(&mut stream).await.unwrap(),
                Some(WireMessage::Hello { .. })
            ));
            protocol::write_handshake_frame(
                &mut stream,
                &WireMessage::Approved {
                    device_id: DeviceId::new(),
                    device_name: "Mac".into(),
                    udp_port: address.port(),
                    session_id: 1,
                },
            )
            .await
            .unwrap();
            let event = timeout(CONNECT_TIMEOUT, engine.event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            engine.handle_network(event).await;
            assert_eq!(engine.snapshot.peers[0].status, PeerStatus::Connected);
            assert!(engine.desktop_connection(id).is_some());
        })
        .await;
}
