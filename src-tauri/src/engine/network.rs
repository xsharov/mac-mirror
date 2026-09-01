fn make_connection(
    key_id: DeviceId,
    hello: Hello,
    address: SocketAddr,
    session_id: SessionId,
    writer: WriteHalf<TcpStream>,
    reader: ReadHalf<TcpStream>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
    outbound: bool,
) -> Connection {
    let (control_tx, control_rx) = tokio_mpsc::channel(CONTROL_QUEUE);
    spawn_connection_tasks(
        key_id,
        session_id,
        reader,
        writer,
        control_rx,
        event_tx,
    );
    Connection {
        key_id,
        remote_device_id: hello.device_id,
        outbound,
        address,
        udp_address: SocketAddr::new(address.ip(), hello.udp_port),
        session_id,
        control_tx,
        last_seen: std::time::Instant::now(),
    }
}

async fn connect_peer(
    peer: PeerConfig,
    settings: AppSettings,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) {
    let address = match normalize_address(&peer.address, settings.listen_port) {
        Ok(address) => address,
        Err(error) => {
            let _ = event_tx
                .send(NetworkEvent::ConnectFailed(peer.id, error))
                .await;
            return;
        }
    };
    let stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            let _ = event_tx
                .send(NetworkEvent::ConnectFailed(peer.id, error.to_string()))
                .await;
            return;
        }
        Err(_) => {
            let _ = event_tx
                .send(NetworkEvent::ConnectFailed(
                    peer.id,
                    "connection timed out".to_owned(),
                ))
                .await;
            return;
        }
    };
    if let Err(error) = stream.set_nodelay(true) {
        let _ = event_tx
            .send(NetworkEvent::ConnectFailed(peer.id, error.to_string()))
            .await;
        return;
    }
    let peer_address = stream.peer_addr().unwrap_or(address);
    let (mut reader, mut writer) = tokio::io::split(stream);
    if let Err(error) = protocol::write_frame(
        &mut writer,
        &WireMessage::hello(
            settings.device_id,
            settings.device_name.clone(),
            settings.listen_port,
        ),
    )
    .await
    {
        let _ = event_tx
            .send(NetworkEvent::ConnectFailed(peer.id, error.to_string()))
            .await;
        return;
    }
    loop {
        match timeout(APPROVAL_TIMEOUT, protocol::read_frame(&mut reader)).await {
            Ok(Ok(Some(WireMessage::AwaitingApproval))) => continue,
            Ok(Ok(Some(WireMessage::Approved {
                session_id,
                device_id,
                device_name,
                udp_port,
            }))) => {
                let hello = Hello {
                    device_id,
                    device_name,
                    udp_port,
                };
                let connection = make_connection(
                    peer.id,
                    hello,
                    peer_address,
                    session_id,
                    writer,
                    reader,
                    event_tx.clone(),
                    true,
                );
                let _ = event_tx.send(NetworkEvent::Connected(connection)).await;
                return;
            }
            Ok(Ok(Some(WireMessage::Rejected { reason }))) => {
                let _ = event_tx.send(NetworkEvent::Rejected(peer.id, reason)).await;
                return;
            }
            Ok(Ok(Some(_))) => continue,
            Ok(Ok(None)) => {
                let _ = event_tx
                    .send(NetworkEvent::ConnectFailed(
                        peer.id,
                        "connection closed".to_owned(),
                    ))
                    .await;
                return;
            }
            Ok(Err(error)) => {
                let _ = event_tx
                    .send(NetworkEvent::ConnectFailed(peer.id, error.to_string()))
                    .await;
                return;
            }
            Err(_) => {
                let _ = event_tx
                    .send(NetworkEvent::ConnectFailed(
                        peer.id,
                        "approval timed out".to_owned(),
                    ))
                    .await;
                return;
            }
        }
    }
}

fn spawn_tcp_listener(listener: TcpListener, event_tx: tokio_mpsc::Sender<NetworkEvent>) {
    tokio::task::spawn_local(async move {
        loop {
            let (stream, address) = match listener.accept().await {
                Ok(value) => value,
                Err(error) => {
                    let _ = event_tx
                        .send(NetworkEvent::ListenerError(error.to_string()))
                        .await;
                    continue;
                }
            };
            if let Err(error) = stream.set_nodelay(true) {
                let _ = event_tx
                    .send(NetworkEvent::ListenerError(error.to_string()))
                    .await;
                continue;
            }
            let tx = event_tx.clone();
            tokio::task::spawn_local(async move {
                let (mut reader, mut writer) = tokio::io::split(stream);
                let hello = match protocol::read_frame(&mut reader).await {
                    Ok(Some(WireMessage::Hello {
                        version,
                        device_id,
                        device_name,
                        udp_port,
                    })) if version == PROTOCOL_VERSION => Hello {
                        device_id,
                        device_name,
                        udp_port,
                    },
                    Ok(Some(WireMessage::Hello { version, .. })) => {
                        let _ = protocol::write_frame(
                            &mut writer,
                            &WireMessage::Rejected {
                                reason: format!("unsupported protocol version {version}"),
                            },
                        )
                        .await;
                        return;
                    }
                    _ => return,
                };
                let _ = protocol::write_frame(&mut writer, &WireMessage::AwaitingApproval).await;
                let _ = tx
                    .send(NetworkEvent::InboundHello {
                        hello,
                        address,
                        writer,
                        reader,
                    })
                    .await;
            });
        }
    });
}

fn spawn_connection_tasks(
    id: DeviceId,
    session_id: SessionId,
    mut reader: ReadHalf<TcpStream>,
    mut writer: WriteHalf<TcpStream>,
    mut control_rx: tokio_mpsc::Receiver<WireMessage>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) {
    let read_tx = event_tx.clone();
    tokio::task::spawn_local(async move {
        loop {
            match protocol::read_frame(&mut reader).await {
                Ok(Some(message)) => {
                    if read_tx
                        .send(NetworkEvent::Wire(id, session_id, message))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(None) => {
                    let _ = read_tx
                        .send(NetworkEvent::Disconnected(
                            id,
                            session_id,
                            "connection closed".to_owned(),
                        ))
                        .await;
                    break;
                }
                Err(error) => {
                    let _ = read_tx
                        .send(NetworkEvent::Disconnected(
                            id,
                            session_id,
                            error.to_string(),
                        ))
                        .await;
                    break;
                }
            }
        }
    });
    tokio::task::spawn_local(async move {
        while let Some(message) = control_rx.recv().await {
            match timeout(CONTROL_WRITE_TIMEOUT, protocol::write_frame(&mut writer, &message)).await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let _ = event_tx
                        .send(NetworkEvent::Disconnected(
                            id,
                            session_id,
                            error.to_string(),
                        ))
                        .await;
                    break;
                }
                Err(_) => {
                    let _ = event_tx
                        .send(NetworkEvent::Disconnected(
                            id,
                            session_id,
                            "control write timed out".to_owned(),
                        ))
                        .await;
                    break;
                }
            }
        }
    });
}

fn spawn_udp_receiver(
    socket: std::sync::Arc<UdpSocket>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) {
    tokio::task::spawn_local(async move {
        let mut buffer = [0_u8; protocol::MAX_DATAGRAM_SIZE];
        loop {
            let Ok((length, address)) = socket.recv_from(&mut buffer).await else {
                break;
            };
            if let Ok(datagram) = protocol::decode_datagram(&buffer[..length]) {
                let _ = event_tx.send(NetworkEvent::Input(address, datagram)).await;
            }
        }
    });
}

fn spawn_udp_sender(
    socket: std::sync::Arc<UdpSocket>,
) -> tokio_mpsc::UnboundedSender<(SocketAddr, protocol::EncodedInputDatagram)> {
    let (tx, mut rx) = tokio_mpsc::unbounded_channel::<(
        SocketAddr,
        protocol::EncodedInputDatagram,
    )>();
    tokio::task::spawn_local(async move {
        while let Some((address, datagram)) = rx.recv().await {
            if let Err(error) = socket.send_to(datagram.as_ref(), address).await {
                log::warn!("input send failed: {error}");
            }
        }
    });
    tx
}
