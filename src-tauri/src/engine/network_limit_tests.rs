use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(start_paused = true)]
async fn silent_and_partial_handshakes_expire_before_manual_approval() {
    for data in [&[][..], &[0, 0, 0, 16, 1]] {
        let (mut reader, mut writer) = tokio::io::duplex(64);
        writer.write_all(data).await.unwrap();
        let start = tokio::time::Instant::now();
        assert_eq!(
            wait_for_approval(&mut reader).await.unwrap_err(),
            "handshake response timed out"
        );
        assert_eq!(start.elapsed(), CONNECT_TIMEOUT);
    }
}

#[tokio::test(start_paused = true)]
async fn retry_delay_is_bounded_even_when_the_edge_is_held() {
    for expedited in [false, true] {
        let (tx, rx) = oneshot::channel();
        if expedited {
            tx.send(()).unwrap();
        }
        let start = tokio::time::Instant::now();
        wait_for_retry(RECONNECT_DELAY, rx).await;
        let expected = if expedited {
            RECONNECT_MIN_DELAY
        } else {
            RECONNECT_DELAY
        };
        assert_eq!(start.elapsed(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn repeated_waiting_messages_do_not_extend_approval_deadline() {
    let (mut reader, mut writer) = tokio::io::duplex(4096);
    let task = tokio::spawn(async move { wait_for_approval(&mut reader).await });
    tokio::task::yield_now().await;
    for _ in 0..4 {
        protocol::write_frame(&mut writer, &WireMessage::AwaitingApproval)
            .await
            .unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(60)).await;
    }
    protocol::write_frame(&mut writer, &WireMessage::AwaitingApproval)
        .await
        .unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(60)).await;
    assert_eq!(task.await.unwrap().unwrap_err(), "approval timed out");
}

#[tokio::test]
async fn outbound_approval_accepts_normal_responses_and_rejects_large_frames() {
    let expected = WireMessage::Approved {
        session_id: 9,
        device_id: DeviceId::new(),
        device_name: "Windows".to_owned(),
        udp_port: 4242,
    };
    for response in [
        expected,
        WireMessage::Rejected {
            reason: "No".to_owned(),
        },
    ] {
        let mut bytes = Vec::new();
        protocol::write_frame(&mut bytes, &WireMessage::AwaitingApproval)
            .await
            .unwrap();
        protocol::write_frame(&mut bytes, &response).await.unwrap();
        let received = wait_for_approval(&mut &bytes[..]).await.unwrap();
        assert_eq!(received.message, response);
        assert!(!received.accepts_media_keys);
    }
    let oversized = ((protocol::MAX_HANDSHAKE_FRAME_SIZE + 1) as u32).to_be_bytes();
    assert!(
        wait_for_approval(&mut &oversized[..])
            .await
            .unwrap_err()
            .contains("4096")
    );
}

async fn hello_client(address: SocketAddr) -> TcpStream {
    let mut client = TcpStream::connect(address).await.unwrap();
    protocol::write_frame(
        &mut client,
        &WireMessage::hello(DeviceId::new(), "test peer", 4242),
    )
    .await
    .unwrap();
    assert_eq!(
        timeout(Duration::from_secs(2), protocol::read_frame(&mut client))
            .await
            .unwrap()
            .unwrap(),
        Some(WireMessage::AwaitingApproval)
    );
    client
}

async fn assert_connection_closed(mut client: TcpStream) {
    let mut byte = [0];
    let read = timeout(Duration::from_secs(2), client.read(&mut byte))
        .await
        .unwrap();
    assert!(matches!(read, Ok(0) | Err(_)));
}

#[tokio::test]
async fn queued_and_pending_connections_keep_admission_until_dropped() {
    LocalSet::new()
        .run_until(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (tx, mut rx) = tokio_mpsc::channel(64);
            let listener_task = spawn_tcp_listener(listener, tx);
            let mut clients = Vec::new();
            let mut events = Vec::new();
            for _ in 0..admission::MAX_PRECONNECTIONS_PER_IP {
                clients.push(hello_client(address).await);
                events.push(rx.recv().await.unwrap());
            }
            assert_connection_closed(TcpStream::connect(address).await.unwrap()).await;
            let pending = match events.pop().unwrap() {
                NetworkEvent::InboundHello {
                    hello,
                    address,
                    writer,
                    reader,
                    admission,
                } => PendingConnection {
                    hello,
                    address,
                    writer,
                    reader,
                    requested_at: std::time::Instant::now(),
                    requested_at_ms: now_ms(),
                    _admission: admission,
                },
                _ => panic!("expected Hello"),
            };
            assert_connection_closed(TcpStream::connect(address).await.unwrap()).await;
            drop(pending);
            clients.push(hello_client(address).await);
            assert!(matches!(
                rx.recv().await,
                Some(NetworkEvent::InboundHello { .. })
            ));
            listener_task.abort();
        })
        .await;
}

#[tokio::test]
async fn transfer_handshake_keeps_its_binding_and_releases_admission_on_drop() {
    LocalSet::new()
        .run_until(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (tx, mut rx) = tokio_mpsc::channel(1);
            let listener_task = spawn_tcp_listener(listener, tx);
            let mut client = TcpStream::connect(address).await.unwrap();
            let binding = TransferBinding::random(7);
            protocol::write_frame(
                &mut client,
                &WireMessage::TransferHello {
                    binding: binding.clone(),
                },
            )
            .await
            .unwrap();
            let event = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            match event {
                NetworkEvent::InboundTransfer {
                    binding: received,
                    admission,
                    ..
                } => {
                    assert_eq!(received, binding);
                    drop(admission);
                }
                _ => panic!("expected TransferHello"),
            }
            let mut oversized = TcpStream::connect(address).await.unwrap();
            oversized
                .write_all(&((protocol::MAX_HANDSHAKE_FRAME_SIZE + 1) as u32).to_be_bytes())
                .await
                .unwrap();
            assert_connection_closed(oversized).await;
            let _valid = hello_client(address).await;
            assert!(matches!(
                rx.recv().await,
                Some(NetworkEvent::InboundHello { .. })
            ));
            listener_task.abort();
        })
        .await;
}
