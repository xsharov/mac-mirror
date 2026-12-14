use super::*;
use tempfile::tempdir;

#[path = "media_tests.rs"]
mod media_tests;

pub(super) fn test_engine(path: &std::path::Path, peers: Vec<PeerConfig>) -> Engine {
    let settings = AppSettings {
        peers,
        ..AppSettings::default()
    };
    Engine::unstarted(
        ConfigStore::new(path),
        settings,
        mpsc::channel().1,
        mpsc::channel().0,
    )
}

#[tokio::test]
async fn failed_saves_keep_the_running_configuration_intact() {
    let directory = tempdir().unwrap();
    let mut peer = PeerConfig::new("192.0.2.1", Edge::Right);
    let mut engine = test_engine(directory.path(), vec![peer.clone()]);
    let before = engine.settings.clone();
    peer.enabled = false;
    assert!(engine.update_peer(peer.clone()).await.is_err());
    assert!(engine.remove_peer(peer.id).await.is_err());
    assert!(
        engine
            .add_peer(PeerConfig::new("192.0.2.2", Edge::Left))
            .await
            .is_err()
    );
    assert!(
        engine
            .update_settings(crate::SettingsRequest {
                device_name: "changed".into(),
                listen_port: 3000,
                clipboard_enabled: false,
                clipboard_shortcuts: ClipboardShortcuts::default(),
                swap_command_control: true,
                windows_layout_switch: false,
                linear_mouse_movement: false,
                predict_mouse_movement: false,
                bluetooth_mouse: false,
                bluetooth_keyboard: false,
                mirror_media_keys: true,
                windows_text_shortcuts: true,
                windows_russian_layout: true,
            })
            .await
            .is_err()
    );
    assert_eq!(engine.settings, before);
    assert_eq!(engine.snapshot.settings, before);
}

#[tokio::test]
async fn keyboard_settings_flow_from_the_ui_to_the_engine_and_disk() {
    let directory = tempdir().unwrap();
    let mut engine = test_engine(&directory.path().join("config.json"), vec![]);
    let mut payload = serde_json::json!({
        "deviceName": "Desk", "listenPort": 4242, "clipboardEnabled": true
    });
    for enabled in [false, true, false] {
        let request = serde_json::from_value(payload.clone()).unwrap();
        engine.update_settings(request).await.unwrap();
        assert_eq!(engine.snapshot.settings.mirror_media_keys, enabled);
        assert_eq!(engine.snapshot.settings.predict_mouse_movement, !enabled);
        assert_eq!(engine.snapshot.settings.bluetooth_mouse, enabled);
        assert_eq!(engine.snapshot.settings.bluetooth_keyboard, enabled);
        assert_eq!(engine.snapshot.settings.windows_text_shortcuts, enabled);
        assert_eq!(engine.snapshot.settings.swap_command_control, enabled);
        assert_eq!(engine.snapshot.settings.windows_russian_layout, enabled);
        assert_eq!(engine.store.load().unwrap(), engine.snapshot.settings);
        payload["mirrorMediaKeys"] = serde_json::json!(!enabled);
        payload["predictMouseMovement"] = serde_json::json!(enabled);
        payload["bluetoothKeyboard"] = serde_json::json!(!enabled);
        payload["bluetoothMouse"] = serde_json::json!(!enabled);
        payload["windowsTextShortcuts"] = serde_json::json!(!enabled);
        payload["swapCommandControl"] = serde_json::json!(!enabled);
        payload["windowsRussianLayout"] = serde_json::json!(!enabled);
    }
}

#[test]
fn endpoints_are_ipv4_with_a_nonzero_port() {
    assert_eq!(
        normalize_address("192.0.2.1", 4242),
        normalize_address("192.0.2.1:4242", 9000)
    );
    for invalid in ["::1", "[::1]:4242", "0.0.0.0", "192.0.2.1:0", "hostname"] {
        assert!(normalize_address(invalid, 4242).is_err());
    }
}

#[tokio::test]
async fn edge_expedites_one_retry_without_replaying_input_after_disconnect() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let peer = PeerConfig::new(address.to_string(), Edge::Left);
            let id = peer.id;
            let mut engine = test_engine(directory.path(), vec![peer.clone()]);
            engine.capture_handles.insert(1, id);
            engine.schedule_connect(peer, RECONNECT_DELAY);
            let attempt = engine.connecting[&id].id();
            for _ in 0..100 {
                engine.handle_capture(Ok((1, CaptureEvent::Begin))).await;
                assert!(engine.control.is_none());
                assert_eq!(engine.connecting[&id].id(), attempt);
            }
            let remote = DeviceId::new();
            for session_id in [17, 18] {
                let (mut client, _) = timeout(Duration::from_millis(1500), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    protocol::read_handshake_frame(&mut client).await.unwrap(),
                    Some(WireMessage::Hello { .. })
                ));
                protocol::write_handshake_frame(
                    &mut client,
                    &WireMessage::Approved {
                        session_id,
                        device_id: remote,
                        device_name: "test".into(),
                        udp_port: address.port(),
                    },
                )
                .await
                .unwrap();
                let event = timeout(Duration::from_secs(2), engine.event_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                engine.handle_network(event).await;
                assert!(engine.control.is_none());
                assert_eq!(engine.connections[&id].session_id, session_id);
                engine.handle_capture(Ok((1, CaptureEvent::Begin))).await;
                let enter = timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                assert!(
                    matches!(enter, WireMessage::Enter { session_id: s, .. } if s == session_id)
                );
                if session_id == 17 {
                    engine.control.as_mut().unwrap().pressed_keys.insert(30);
                    drop(client);
                    let event = timeout(Duration::from_secs(2), engine.event_rx.recv())
                        .await
                        .unwrap()
                        .unwrap();
                    engine.handle_network(event).await;
                    assert!(engine.control.is_none() && engine.snapshot.active_peer.is_none());
                    assert!(engine.connecting.contains_key(&id));
                } else {
                    assert!(engine.control.as_ref().unwrap().pressed_keys.is_empty());
                }
            }
        })
        .await;
}

#[tokio::test]
async fn ignores_late_approval_after_disable_and_reenable() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let mut peer = PeerConfig::new(address.to_string(), Edge::Right);
            let mut engine = test_engine(&directory.path().join("config.json"), vec![peer.clone()]);
            engine.spawn_connect(peer.clone());
            let attempt = engine.connecting[&peer.id].id();
            engine.spawn_connect(peer.clone());
            assert_eq!(attempt, engine.connecting[&peer.id].id());
            let (mut stream, _) = timeout(Duration::from_secs(2), listener.accept())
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
                    session_id: 23,
                    device_id: DeviceId::new(),
                    device_name: "test".into(),
                    udp_port: address.port(),
                },
            )
            .await
            .unwrap();
            let late = timeout(Duration::from_secs(2), engine.event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(late, NetworkEvent::ConnectResult(_, _, Ok(_))));
            peer.enabled = false;
            engine.update_peer(peer.clone()).await.unwrap();
            assert!(engine.connecting.is_empty());
            peer.enabled = true;
            engine.update_peer(peer.clone()).await.unwrap();
            let new_attempt = engine.connecting[&peer.id].id();
            assert_ne!(attempt, new_attempt);
            engine.handle_network(late).await;
            assert!(engine.connections.is_empty());
            assert_eq!(engine.connecting[&peer.id].id(), new_attempt);
            engine.remove_peer(peer.id).await.unwrap();
            assert!(engine.connecting.is_empty());
        })
        .await;
}

pub(super) async fn inbound(device_id: DeviceId, udp_port: u16) -> (TcpStream, NetworkEvent) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (stream, address) = listener.accept().await.unwrap();
    let (reader, writer) = tokio::io::split(stream);
    let admission = AdmissionLimiter::default()
        .try_acquire(address.ip())
        .unwrap();
    (
        client,
        NetworkEvent::InboundHello {
            hello: Hello {
                device_id,
                device_name: "remote".into(),
                udp_port,
                accepts_media_keys: false,
            },
            address,
            writer,
            reader,
            admission,
        },
    )
}

#[tokio::test]
async fn a_full_network_queue_cannot_hide_a_lost_key_release() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let id = DeviceId::new();
            let mut engine = test_engine(directory.path(), vec![]);
            engine.settings.approve(id);
            let (_client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let (control, _rx) = tokio_mpsc::channel(1);
            engine.connections.get_mut(&id).unwrap().control_tx = control;
            let (events, mut rx) = tokio_mpsc::channel(1);
            engine.event_tx = events;
            engine
                .event_tx
                .try_send(NetworkEvent::ListenerError("busy".to_string()))
                .unwrap();
            engine.send_control(id, WireMessage::Ping { nonce: 3 });
            engine.send_control(id, WireMessage::Ping { nonce: 4 });
            assert!(!engine.connections[&id].control_failed.get());
            let up = protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                time: 0,
                key: input_event::scancode::Linux::KeySpace as u32,
                state: 0,
            });
            engine.send_reliable_input(id, 10, up);
            engine.send_reliable_input(id, 10, up);
            assert!(engine.connections[&id].control_failed.get());
            assert!(matches!(
                rx.recv().await,
                Some(NetworkEvent::ListenerError(_))
            ));
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(event,NetworkEvent::Disconnected(peer,_,_) if peer==id));
            engine.handle_network(event).await;
            assert!(engine.connections.is_empty());
            tokio::task::yield_now().await;
            assert!(rx.try_recv().is_err());
        })
        .await;
}

#[tokio::test]
async fn approval_only_applies_to_the_displayed_request() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(&directory.path().join("config.json"), vec![]);
            let id = DeviceId::new();
            let (_first, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let first = engine.snapshot.pending_approvals[0].request_id;
            let (_second, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let second = engine.snapshot.pending_approvals[0].request_id;
            assert_ne!(first, second);
            assert!(engine.approve(first).await.is_err());
            assert!(engine.reject(first).await.is_err());
            assert!(!engine.settings.is_approved(id));
            assert_eq!(engine.pending.len(), 1);
            engine.approve(second).await.unwrap();
            assert!(engine.store.load().unwrap().is_approved(id));
            assert_eq!(engine.connections.len(), 1);
        })
        .await;
}

#[tokio::test]
async fn a_disabled_device_cannot_reconnect_using_a_previous_approval() {
    let directory = tempdir().unwrap();
    let mut peer = PeerConfig::new("127.0.0.1", Edge::Right);
    peer.enabled = false;
    let mut engine = test_engine(&directory.path().join("config.json"), vec![peer]);
    let id = DeviceId::new();
    engine.settings.approve(id);
    let (_client, hello) = inbound(id, 4242).await;
    engine.handle_network(hello).await;
    assert!(engine.connections.is_empty());
    assert!(engine.pending.is_empty());
    assert!(
        engine
            .add_peer(PeerConfig::new("127.0.0.1:4242", Edge::Left))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn oversized_udp_does_not_stop_input_or_pass_as_a_truncated_event() {
    LocalSet::new()
        .run_until(async {
            let receiver = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let destination = receiver.local_addr().unwrap();
            let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let (tx, mut rx) = tokio_mpsc::channel(2);
            let task = spawn_udp_receiver(receiver, tx);
            let motion = protocol::InputEvent::Pointer(protocol::PointerEvent::Motion {
                time: 0,
                dx: 1.0,
                dy: 2.0,
            });
            let packet = |sequence| {
                protocol::encode_datagram(&InputDatagram::new(1, 2, sequence, motion)).unwrap()
            };
            let mut oversized = packet(1).as_ref().to_vec();
            oversized.resize(2048, 0);
            sender.send_to(&oversized, destination).await.unwrap();
            sender
                .send_to(packet(2).as_ref(), destination)
                .await
                .unwrap();
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(event, NetworkEvent::Input(_, input, _) if input.sequence == 2));
            task.abort();
        })
        .await;
}

#[tokio::test]
async fn rotated_mac_returns_over_tcp_only_for_the_active_transfer() {
    use super::pointer_motion::{Bounds, Point, PointerMotion};
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(directory.path(), vec![]);
            let id = DeviceId::new();
            engine.settings.approve(id);
            let (mut client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session_id = engine.connections[&id].session_id;
            protocol::read_handshake_frame(&mut client)
                .await
                .unwrap()
                .unwrap();
            engine.receiving = Some(ReceivingState::new(id, 42, 3));
            engine.snapshot.controlled_by = Some(id);
            engine.handle_network(NetworkEvent::ReturnEdge(2)).await;
            assert!(engine.receiving.is_some());
            let origin = Point { x: 0.0, y: 0.0 };
            let mut displays = vec![Bounds {
                origin,
                width: 2560.0,
                height: 1440.0,
            }];
            let mut motion = PointerMotion::default();
            motion.enter(Edge::Left.opposite());
            motion.advance(origin, 2000.0, 0.0, true, &displays);
            motion.refresh_displays(
                &mut displays,
                vec![Bounds {
                    origin,
                    width: 1440.0,
                    height: 2560.0,
                }],
            );
            let point = Point {
                x: 1430.0,
                y: 1500.0,
            };
            motion.advance(point, 10.0, 0.0, true, &displays);
            assert!(motion.returning());
            engine.handle_network(NetworkEvent::ReturnEdge(3)).await;
            assert!(engine.receiving.is_none());
            assert_eq!(engine.snapshot.controlled_by, None);
            let response = timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                response,
                Some(WireMessage::Leave {
                    session_id,
                    transfer_id: 42
                })
            );
            assert!(engine.connections.contains_key(&id));
        })
        .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn udp_reception_keeps_running_while_mac_emulation_is_blocked() {
    LocalSet::new()
        .run_until(async {
            let receiver = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let destination = receiver.local_addr().unwrap();
            let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let (tx, mut rx) = tokio_mpsc::channel(64);
            let task = spawn_udp_receiver(receiver, tx.clone());
            let service = EmulationService::start(
                Some(input_emulation::Backend::Dummy),
                true,
                true,
                false,
                tx,
            )
            .await
            .unwrap();
            let (entered, paused) = oneshot::channel();
            let (resume, wait) = mpsc::channel();
            service
                .request_tx
                .send(EmulationRequest::Pause(entered, wait))
                .unwrap();
            assert_ne!(paused.await.unwrap(), thread::current().id());
            let motion = protocol::InputEvent::Pointer(protocol::PointerEvent::Motion {
                time: 0,
                dx: 1.0,
                dy: -0.5,
            });
            for sequence in 1..=44 {
                let packet =
                    protocol::encode_datagram(&InputDatagram::new(1, 2, sequence, motion)).unwrap();
                sender.send_to(packet.as_ref(), destination).await.unwrap();
                let event = timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    matches!(event, NetworkEvent::Input(_, input, _) if input.sequence == sequence)
                );
            }
            resume.send(()).unwrap();
            service.terminate().await;
            task.abort();
        })
        .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn mac_pointer_returns_to_windows_without_a_native_capture_event() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(directory.path(), vec![]);
            let id = DeviceId::new();
            engine.settings.approve(id);
            let (mut client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session_id = engine.connections[&id].session_id;
            protocol::read_handshake_frame(&mut client)
                .await
                .unwrap()
                .unwrap();
            let capture = InputCapture::new(Some(input_capture::Backend::Dummy))
                .await
                .unwrap();
            engine.capture = Some(CaptureService::start(capture));
            engine.emulation = Some(
                EmulationService::start(
                    Some(input_emulation::Backend::Dummy),
                    true,
                    true,
                    false,
                    engine.event_tx.clone(),
                )
                .await
                .unwrap(),
            );
            assert!(!macos_pointer::display_bounds().is_empty());
            for transfer_id in [10, 11] {
                engine
                    .handle_wire(
                        id,
                        WireMessage::Enter {
                            session_id,
                            transfer_id,
                            edge: Edge::Right,
                            position: 0.5,
                        },
                    )
                    .await;
                let ack = timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    ack,
                    Some(WireMessage::Ack {
                        session_id,
                        transfer_id
                    })
                );
                let source = engine.connections[&id].udp_address;
                let outward = protocol::InputEvent::Pointer(protocol::PointerEvent::Motion {
                    time: 0,
                    dx: 1_000_000.0,
                    dy: 0.0,
                });
                for sequence in 1..=4 {
                    engine
                        .handle_input(
                            source,
                            InputDatagram::new(session_id, transfer_id, sequence, outward),
                            std::time::Instant::now().into(),
                        )
                        .await;
                }
                let event = timeout(Duration::from_secs(2), engine.event_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(event, NetworkEvent::ReturnEdge(_)));
                engine.handle_network(event).await;
                let leave = timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    leave,
                    Some(WireMessage::Leave {
                        session_id,
                        transfer_id
                    })
                );
                assert!(engine.event_rx.is_empty());
                assert!(engine.receiving.is_none());
                assert!(engine.snapshot.controlled_by.is_none());
            }
            engine.emulation.as_ref().unwrap().terminate().await;
            engine.capture.as_ref().unwrap().terminate().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn manual_release_ends_an_incoming_session_and_notifies_the_sender() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(directory.path(), vec![]);
            let id = DeviceId::new();
            engine.settings.approve(id);
            let (mut client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session_id = engine.connections[&id].session_id;
            assert!(matches!(
                protocol::read_handshake_frame(&mut client).await.unwrap(),
                Some(WireMessage::Approved { .. })
            ));
            engine.receiving = Some(ReceivingState::new(id, 42, 3));
            engine.snapshot.controlled_by = Some(id);
            let (tx, rx) = mpsc::channel();
            engine.command_rx = rx;
            let (reply, result) = mpsc::channel();
            tx.send(EngineCommand::Release(reply)).unwrap();
            engine.drain_commands().await;
            result.try_recv().unwrap();
            assert!(engine.receiving.is_none());
            assert!(engine.snapshot.controlled_by.is_none());
            let leave = timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                leave,
                Some(WireMessage::Leave {
                    session_id,
                    transfer_id: 42
                })
            );
        })
        .await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_advertises_idle_support_on_ack_and_cancels_the_stop_timer_on_click() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(directory.path(), vec![]);
            let id = DeviceId::new();
            engine.settings.approve(id);
            let (_client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session_id = engine.connections[&id].session_id;
            let (sender, mut packets) = tokio_mpsc::unbounded_channel();
            engine.udp_sender = Some(sender);
            engine.begin_control(id).await.unwrap();
            let transfer_id = engine.control.as_ref().unwrap().transfer_id;
            assert!(packets.is_empty());
            engine
                .handle_wire(
                    id,
                    WireMessage::Ack {
                        session_id,
                        transfer_id,
                    },
                )
                .await;
            let initial = packets.try_recv().unwrap().value.1;
            let packet = protocol::decode_datagram(initial.as_ref()).unwrap();
            assert_eq!(packet.event, motion_timing::MOTION_IDLE);
            assert_eq!(
                (packet.session_id, packet.transfer_id),
                (session_id, transfer_id)
            );
            let motion = protocol::InputEvent::Pointer(protocol::PointerEvent::Motion {
                time: 12,
                dx: 4.,
                dy: -1.,
            });
            engine.send_input(id, transfer_id, motion);
            assert!(engine.control.as_ref().unwrap().motion_idle_at.is_some());
            let packet = packets.try_recv().unwrap().value.1;
            assert_eq!(protocol::decode_datagram(&packet).unwrap().event, motion);
            engine.send_input(
                id,
                transfer_id,
                protocol::InputEvent::Pointer(protocol::PointerEvent::Button {
                    time: 0,
                    button: input_event::BTN_LEFT,
                    state: 1,
                }),
            );
            assert!(engine.control.as_ref().unwrap().motion_idle_at.is_none());
            assert!(packets.is_empty());
            engine.release_input().await;
            assert!(engine.control.is_none());
        })
        .await;
}

#[tokio::test]
async fn slow_handoff_preserves_motion_and_keys_and_expires_without_an_ack() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(directory.path(), vec![]);
            let id = DeviceId::new();
            engine.settings.approve(id);
            let (_client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session_id = engine.connections[&id].session_id;
            engine.begin_control(id).await.unwrap();
            engine.capture_handles.insert(1, id);
            for time in 0..1000 {
                let motion = input_event::Event::Pointer(input_event::PointerEvent::Motion {
                    time,
                    dx: 1.0,
                    dy: -2.0,
                });
                engine
                    .handle_capture(Ok((1, CaptureEvent::Input(motion))))
                    .await;
            }
            let key = input_event::Event::Keyboard(input_event::KeyboardEvent::Key {
                time: 1001,
                key: 30,
                state: 1,
            });
            engine
                .handle_capture(Ok((1, CaptureEvent::Input(key))))
                .await;
            let control = engine.control.as_ref().unwrap();
            assert_eq!(control.pending_inputs.len(), 2);
            assert!(matches!(
                control.pending_inputs[0],
                protocol::InputEvent::Pointer(protocol::PointerEvent::Motion {
                    dx: 1000.0,
                    dy: -2000.0,
                    ..
                })
            ));
            assert_eq!(
                engine.connections[&id].control_tx.capacity(),
                CONTROL_QUEUE - 1
            );
            let transfer_id = control.transfer_id;
            engine
                .handle_wire(
                    id,
                    WireMessage::Ack {
                        session_id,
                        transfer_id,
                    },
                )
                .await;
            assert!(engine.control.as_ref().unwrap().pressed_keys.contains(&30));
            tokio::time::pause();
            tokio::time::advance(CONTROL_ACK_TIMEOUT).await;
            engine.expire_unacknowledged_control().await;
            assert!(engine.control.is_some());
            engine.release_input().await;
            engine.begin_control(id).await.unwrap();
            tokio::time::advance(CONTROL_ACK_TIMEOUT).await;
            engine.expire_unacknowledged_control().await;
            assert!(engine.control.is_none());
            assert_eq!(engine.snapshot.active_peer, None);
        })
        .await;
}

#[test]
fn shutdown_timeout_does_not_join_a_stalled_thread() {
    let (release, stalled) = mpsc::channel::<()>();
    let worker = thread::spawn(move || {
        let _ = stalled.recv_timeout(Duration::from_secs(2));
    });
    let handle = EngineHandle {
        tx: mpsc::channel().0,
        worker: Arc::new(Mutex::new(Some(worker))),
    };
    assert!(handle.shutdown_with_timeout(Duration::ZERO).is_err());
    release.send(()).unwrap();
    handle.shutdown_and_wait().unwrap();
}

#[tokio::test]
async fn busy_tcp_port_releases_udp_and_a_later_retry_starts_both_listeners_once() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let mut engine = test_engine(directory.path(), vec![]);
            let mut available = None;
            for _ in 0..16 {
                let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
                if let Ok(tcp) = TcpListener::bind(udp.local_addr().unwrap()).await {
                    available = Some(tcp);
                    break;
                }
            }
            let occupied = available.expect("no port available for both UDP and TCP");
            let address = occupied.local_addr().unwrap();
            engine.settings.listen_port = address.port();
            engine.start_network().await;
            assert!(
                engine
                    .network_error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("cannot listen for connections"))
            );
            assert!(engine.udp_sender.is_none());
            assert!(engine.network_tasks.is_empty());
            let free = UdpSocket::bind(address).await.unwrap();
            drop(free);
            drop(occupied);
            engine.start_network().await;
            engine.start_network().await;
            assert!(engine.network_error.is_none());
            assert!(engine.udp_sender.is_some());
            assert_eq!(engine.network_tasks.len(), 3);
            for task in engine.network_tasks {
                task.abort();
            }
        })
        .await;
}
