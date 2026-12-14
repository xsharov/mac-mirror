use super::*;

#[tokio::test]
async fn local_playback_requires_one_capable_peer_and_no_input_handoff() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let id = DeviceId::new();
            let mut engine = test_engine(directory.path(), vec![]);
            engine.settings.approve(id);
            let (mut client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            protocol::read_handshake_frame(&mut client)
                .await
                .unwrap()
                .unwrap();
            let session_id = engine.connections[&id].session_id;
            let playback = protocol::PlaybackKey::PlayPause;
            let capacity = engine.connections[&id].control_tx.capacity();
            let send = || NetworkEvent::LocalMediaKey(playback);
            engine.handle_network(send()).await;
            assert_eq!(engine.connections[&id].control_tx.capacity(), capacity);
            engine.settings.mirror_media_keys = true;
            engine.handle_network(send()).await;
            assert_eq!(engine.connections[&id].control_tx.capacity(), capacity);
            engine.connections.get_mut(&id).unwrap().accepts_media_keys = true;
            engine.settings.mirror_media_keys = false;
            engine.handle_network(send()).await;
            assert_eq!(engine.connections[&id].control_tx.capacity(), capacity);
            engine.settings.mirror_media_keys = true;
            for command in [
                playback,
                protocol::PlaybackKey::Stop,
                protocol::PlaybackKey::Next,
                protocol::PlaybackKey::Previous,
            ] {
                engine
                    .handle_network(NetworkEvent::LocalMediaKey(command))
                    .await;
                assert_eq!(
                    timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
                        .await
                        .unwrap()
                        .unwrap(),
                    Some(WireMessage::MediaKey {
                        session_id,
                        command
                    })
                );
            }
            assert!(engine.accepts_playback_from(id, session_id));
            assert!(!engine.accepts_playback_from(id, session_id.wrapping_add(1)));
            engine.receiving = Some(ReceivingState::new(id, 38, 7));
            assert!(!engine.accepts_playback_from(id, session_id));
            engine.handle_network(send()).await;
            assert_eq!(engine.connections[&id].control_tx.capacity(), capacity);
            engine.receiving = None;
            engine.begin_control(id).await.unwrap();
            engine.handle_network(send()).await;
            assert_eq!(engine.connections[&id].control_tx.capacity(), capacity - 1);
            engine.control = None;
            let other = DeviceId::new();
            engine.settings.approve(other);
            let (_second, mut hello) = inbound(other, 4243).await;
            if let NetworkEvent::InboundHello { hello, .. } = &mut hello {
                hello.accepts_media_keys = true;
            }
            engine.handle_network(hello).await;
            let capacities = || {
                engine
                    .connections
                    .values()
                    .map(|connection| connection.control_tx.capacity())
                    .sum::<usize>()
            };
            let before = capacities();
            engine.mirror_playback_key(playback);
            assert_eq!(before, capacities());
            engine.settings.approved_device_ids.clear();
            assert!(!engine.accepts_playback_from(id, session_id));
        })
        .await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn print_screen_uses_the_active_reliable_channel_and_playback_needs_no_audio() {
    LocalSet::new()
        .run_until(async {
            let directory = tempdir().unwrap();
            let id = DeviceId::new();
            let mut engine = test_engine(directory.path(), vec![]);
            engine.settings.approve(id);
            let (_client, hello) = inbound(id, 4242).await;
            engine.handle_network(hello).await;
            let session_id = engine.connections[&id].session_id;
            let (playback_tx, commands) = mpsc::sync_channel(1);
            engine.playback_tx = Some(playback_tx);
            assert!(engine.emulation.is_none());
            let playback = |session_id| WireMessage::MediaKey {
                session_id,
                command: protocol::PlaybackKey::Stop,
            };
            engine
                .handle_wire(id, playback(session_id.wrapping_add(1)))
                .await;
            assert!(commands.try_recv().is_err());
            engine.handle_wire(id, playback(session_id)).await;
            assert_eq!(commands.try_recv().unwrap(), protocol::PlaybackKey::Stop);
            let (tx, mut requests) = tokio_mpsc::unbounded_channel();
            let (terminate_tx, _) = tokio_mpsc::unbounded_channel();
            engine.emulation = Some(EmulationService {
                request_tx: tx,
                terminate_tx,
            });
            let key = input_event::scancode::Linux::KeySysrq as u32;
            let event = protocol::InputEvent::Keyboard(protocol::KeyboardEvent::Key {
                time: 0,
                key,
                state: 1,
            });
            let input = |transfer_id| WireMessage::Input {
                session_id,
                transfer_id,
                sequence: 1,
                event,
            };
            engine.handle_wire(id, input(8)).await;
            engine.receiving = Some(ReceivingState::new(id, 8, 7));
            engine.handle_wire(id, input(9)).await;
            engine.handle_wire(id, playback(session_id)).await;
            assert!(commands.try_recv().is_err());
            engine
                .consume_input(id, 8, 1, event, Some(std::time::Instant::now().into()))
                .await;
            assert!(requests.is_empty());
            engine.handle_wire(id, input(8)).await;
            engine.handle_wire(id, input(8)).await;
            let EmulationRequest::Consume(press, 7, _) = requests.try_recv().unwrap() else {
                panic!()
            };
            assert!(requests.is_empty());
            let mut fired = false;
            special_keys::SpecialKeys::default()
                .consume(press, |action| {
                    fired = matches!(action, special_keys::Action::ScreenshotToolbar);
                    Ok(())
                })
                .unwrap();
            assert!(fired);
        })
        .await;
}
