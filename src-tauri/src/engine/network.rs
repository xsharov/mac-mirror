#[allow(clippy::too_many_arguments)]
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
    let tasks = spawn_connection_tasks(key_id, session_id, reader, writer, control_rx, event_tx);
    Connection {
        key_id,
        remote_device_id: hello.device_id,
        remote_device_name: hello.device_name,
        outbound,
        address,
        udp_address: SocketAddr::new(address.ip(), hello.udp_port),
        session_id,
        control_tx,
        _tasks: tasks,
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
    let hello_result = timeout(
        CONTROL_WRITE_TIMEOUT,
        protocol::write_handshake_frame(
            &mut writer,
            &WireMessage::hello(
                settings.device_id,
                protocol::handshake_device_name(&settings.device_name),
                settings.listen_port,
            ),
        ),
    )
    .await
    .map_err(|_| "handshake write timed out".to_owned())
    .and_then(|result| result.map_err(|error| error.to_string()));
    if let Err(error) = hello_result {
        let _ = event_tx
            .send(NetworkEvent::ConnectFailed(peer.id, error))
            .await;
        return;
    }
    match wait_for_approval(&mut reader).await {
        Ok(WireMessage::Approved {
            session_id,
            device_id,
            device_name,
            udp_port,
        }) => {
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
        }
        Ok(WireMessage::Rejected { reason }) => {
            let _ = event_tx.send(NetworkEvent::Rejected(peer.id, reason)).await;
        }
        response => {
            let error = response
                .err()
                .unwrap_or_else(|| "unexpected approval response".to_owned());
            let _ = event_tx
                .send(NetworkEvent::ConnectFailed(peer.id, error))
                .await;
        }
    }
}

async fn wait_for_approval<R>(reader: &mut R) -> Result<WireMessage, String>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let deadline = tokio::time::Instant::now() + APPROVAL_TIMEOUT;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("approval timed out".to_owned());
        }
        let message = tokio::time::timeout_at(deadline, protocol::read_handshake_frame(reader))
            .await
            .map_err(|_| "approval timed out".to_owned())?
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "connection closed".to_owned())?;
        match message {
            WireMessage::AwaitingApproval => {}
            response @ (WireMessage::Approved { .. } | WireMessage::Rejected { .. }) => {
                return Ok(response);
            }
            _ => return Err("unexpected approval response".to_owned()),
        }
    }
}

fn spawn_tcp_listener(
    listener: TcpListener,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) -> tokio::task::AbortHandle {
    let limiter = AdmissionLimiter::default();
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
            let Some(admission) = limiter.try_acquire(address.ip()) else {
                continue;
            };
            if let Err(error) = stream.set_nodelay(true) {
                let _ = event_tx
                    .send(NetworkEvent::ListenerError(error.to_string()))
                    .await;
                continue;
            }
            let tx = event_tx.clone();
            tokio::task::spawn_local(async move {
                let _ = timeout(
                    CONTROL_WRITE_TIMEOUT,
                    receive_initial_connection(stream, address, tx, admission),
                )
                .await;
            });
        }
    })
    .abort_handle()
}

async fn receive_initial_connection(
    stream: TcpStream,
    address: SocketAddr,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
    admission: AdmissionPermit,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let first = match protocol::read_handshake_frame(&mut reader).await {
        Ok(Some(message)) => message,
        _ => return,
    };
    let hello = match first {
        WireMessage::TransferHello { binding } => {
            let _ = event_tx
                .send(NetworkEvent::InboundTransfer {
                    binding,
                    address,
                    writer,
                    reader,
                    admission,
                })
                .await;
            return;
        }
        WireMessage::Hello {
            version,
            device_id,
            device_name,
            udp_port,
        } if version == PROTOCOL_VERSION => Hello {
            device_id,
            device_name,
            udp_port,
        },
        WireMessage::Hello { version, .. } => {
            let _ = protocol::write_handshake_frame(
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
    if protocol::write_handshake_frame(&mut writer, &WireMessage::AwaitingApproval)
        .await
        .is_err()
    {
        return;
    }
    let _ = event_tx
        .send(NetworkEvent::InboundHello {
            hello,
            address,
            writer,
            reader,
            admission,
        })
        .await;
}

fn spawn_connection_tasks(
    id: DeviceId,
    session_id: SessionId,
    mut reader: ReadHalf<TcpStream>,
    mut writer: WriteHalf<TcpStream>,
    mut control_rx: tokio_mpsc::Receiver<WireMessage>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) -> ConnectionTasks {
    let read_tx = event_tx.clone();
    let reader = tokio::task::spawn_local(async move {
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
    let writer = tokio::task::spawn_local(async move {
        while let Some(message) = control_rx.recv().await {
            let _span = Span::new(Timing::ControlWrite);
            match timeout(
                CONTROL_WRITE_TIMEOUT,
                protocol::write_frame(&mut writer, &message),
            )
            .await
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
    ConnectionTasks {
        reader: reader.abort_handle(),
        writer: writer.abort_handle(),
    }
}

fn spawn_udp_receiver(
    socket: std::sync::Arc<UdpSocket>,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) -> tokio::task::AbortHandle {
    tokio::task::spawn_local(async move {
        let mut buffer = [0_u8; protocol::MAX_DATAGRAM_SIZE];
        loop {
            let Ok((length, address)) = socket.recv_from(&mut buffer).await else {
                break;
            };
            if let Ok(datagram) = protocol::decode_datagram(&buffer[..length]) {
                diagnostics::count(Counter::UdpReceived);
                let _ = event_tx
                    .send(NetworkEvent::Input(
                        address,
                        datagram,
                        std::time::Instant::now(),
                    ))
                    .await;
            } else {
                diagnostics::count(Counter::UdpInvalid);
            }
        }
    })
    .abort_handle()
}

fn spawn_udp_sender(
    socket: std::sync::Arc<UdpSocket>,
) -> (
    tokio_mpsc::UnboundedSender<Queued<(SocketAddr, protocol::EncodedInputDatagram)>>,
    tokio::task::AbortHandle,
) {
    let (tx, mut rx) =
        tokio_mpsc::unbounded_channel::<Queued<(SocketAddr, protocol::EncodedInputDatagram)>>();
    let task = tokio::task::spawn_local(async move {
        while let Some(queued) = rx.recv().await {
            diagnostics::pending(Gauge::UdpSend, -1);
            diagnostics::elapsed(Timing::UdpSendQueue, queued.at.elapsed());
            let (address, datagram) = queued.value;
            if let Err(error) = socket.send_to(datagram.as_ref(), address).await {
                diagnostics::count(Counter::UdpSendErrors);
                log::warn!("input send failed: {error}");
            } else {
                diagnostics::count(Counter::UdpSent);
            }
        }
    });
    (tx, task.abort_handle())
}

#[cfg(test)]
mod network_limit_tests {
    include!("network_limit_tests.rs");
}

#[cfg(test)]
mod task_tests {
    use super::*;

    #[tokio::test]
    async fn dropping_connection_tasks_aborts_both_halves() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let reader = tokio::task::spawn_local(std::future::pending::<()>());
                let writer = tokio::task::spawn_local(std::future::pending::<()>());
                let tasks = ConnectionTasks {
                    reader: reader.abort_handle(),
                    writer: writer.abort_handle(),
                };
                drop(tasks);
                assert!(reader.await.unwrap_err().is_cancelled());
                assert!(writer.await.unwrap_err().is_cancelled());
            })
            .await;
    }
}
