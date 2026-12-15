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
        login_only: false,
        bluetooth: None,
        key_id,
        remote_device_id: hello.device_id,
        remote_device_name: hello.device_name,
        accepts_media_keys: hello.accepts_media_keys,
        outbound,
        address,
        udp_address: SocketAddr::new(address.ip(), hello.udp_port),
        session_id,
        control_tx,
        control_failed: std::cell::Cell::new(false),
        _tasks: tasks,
        last_seen: std::time::Instant::now(),
    }
}

enum ConnectError {
    Failed(String),
    Rejected(String),
    AwaitingLogin,
}

async fn connect_peer(
    peer: PeerConfig,
    address: SocketAddr,
    settings: AppSettings,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) -> Result<Connection, ConnectError> {
    use ConnectError::{Failed, Rejected};
    let stream = match timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            diagnostics::event(
                "network.connect_failed",
                serde_json::json!({
                    "reason": format!("{:?}", error.kind()), "os_code":error.raw_os_error(),
                }),
            );
            let message = if error.kind() == std::io::ErrorKind::ConnectionRefused {
                "Connection refused. Check that Mac Mirror is running on the other device. Retrying automatically.".to_owned()
            } else {
                error.to_string()
            };
            return Err(Failed(message));
        }
        Err(_) => {
            diagnostics::event(
                "network.connect_failed",
                serde_json::json!({"reason":"timeout"}),
            );
            return Err(Failed("connection timed out".to_owned()));
        }
    };
    stream
        .set_nodelay(true)
        .map_err(|error| Failed(error.to_string()))?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    timeout(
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
    .map_err(|_| Failed("handshake write timed out".to_owned()))?
    .map_err(|error| Failed(error.to_string()))?;
    let response = wait_for_approval(&mut reader).await.map_err(|error| {
        diagnostics::event(
            "network.handshake_failed",
            serde_json::json!({
                "timeout":error.ends_with("timed out"),
            }),
        );
        Failed(error)
    })?;
    match response.message {
        WireMessage::AwaitingApproval if response.awaiting_login => {
            #[cfg(windows)]
            if let Some(key) = crate::startup::login_key(peer.id).map_err(Failed)? {
                return boot::connect(reader.unsplit(writer), peer.id, address, event_tx, key).await;
            }
            Err(ConnectError::AwaitingLogin)
        }
        WireMessage::Approved {
            session_id,
            device_id,
            device_name,
            udp_port,
        } if device_id != settings.device_id && udp_port != 0 => Ok(make_connection(
            peer.id,
            Hello {
                device_id,
                device_name,
                udp_port,
                accepts_media_keys: response.accepts_media_keys,
            },
            address,
            session_id,
            writer,
            reader,
            event_tx,
            true,
        )),
        WireMessage::Rejected { reason } => Err(Rejected(reason)),
        _ => Err(Rejected("invalid approval response".to_owned())),
    }
}

async fn wait_for_approval<R>(reader: &mut R) -> Result<protocol::PeerHandshake, String>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let start = tokio::time::Instant::now();
    let mut deadline = start + CONNECT_TIMEOUT;
    let mut failure = "handshake response timed out";
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(failure.to_owned());
        }
        let response = tokio::time::timeout_at(deadline, protocol::read_peer_handshake(reader))
            .await
            .map_err(|_| failure.to_owned())?
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "connection closed".to_owned())?;
        match response.message {
            WireMessage::AwaitingApproval if response.awaiting_login => return Ok(response),
            WireMessage::AwaitingApproval => {
                deadline = start + APPROVAL_TIMEOUT;
                failure = "approval timed out";
            }
            WireMessage::Approved { .. } | WireMessage::Rejected { .. } => {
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
    let first = match protocol::read_peer_handshake(&mut reader).await {
        Ok(Some(message)) => message,
        _ => return,
    };
    let hello = match first.message {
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
            accepts_media_keys: first.accepts_media_keys,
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
        let mut buffer = vec![0_u8; u16::MAX as usize];
        #[cfg(target_os = "macos")]
        let receiver = mac_udp::Receiver::new(&socket);
        loop {
            #[cfg(target_os = "macos")]
            let result = receiver
                .recv(&mut buffer)
                .await
                .map(|(length, address, wait)| {
                    if let Some(wait) = wait {
                        diagnostics::elapsed(Timing::UdpKernelWait, wait);
                    }
                    (length, address, wait)
                });
            #[cfg(not(target_os = "macos"))]
            let result = socket
                .recv_from(&mut buffer)
                .await
                .map(|(n, addr)| (n, addr, None));
            let (length, address, kernel_wait) = match result {
                Ok(received) => received,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    if event_tx
                        .send(NetworkEvent::ListenerError(format!(
                            "UDP input receive failed: {error}"
                        )))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    sleep(Duration::from_millis(250)).await;
                    continue;
                }
            };
            let arrival = motion_timing::Arrival {
                read_at: std::time::Instant::now(),
                kernel_wait,
            };
            if let Ok(datagram) = protocol::decode_datagram(&buffer[..length]) {
                diagnostics::count(Counter::UdpReceived);
                let _ = event_tx
                    .send(NetworkEvent::Input(address, datagram, arrival))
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
            let start = std::time::Instant::now();
            let result = socket.send_to(datagram.as_ref(), address).await;
            diagnostics::elapsed(Timing::UdpSendCall, start.elapsed());
            if let Err(error) = result {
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
    async fn both_ends_preserve_the_advertised_media_capability() {
        LocalSet::new()
            .run_until(async {
                let directory = tempfile::tempdir().unwrap();
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let mut server = Engine::unstarted(
                    ConfigStore::new(directory.path().join("config.json")),
                    AppSettings::default(),
                    mpsc::channel().1,
                    mpsc::channel().0,
                );
                let client = AppSettings::default();
                let id = client.device_id;
                server.settings.approve(id);
                let listener_task = spawn_tcp_listener(listener, server.event_tx.clone());
                let peer = PeerConfig::new(address.to_string(), Edge::Right);
                let outbound = tokio::task::spawn_local(connect_peer(
                    peer,
                    address,
                    client,
                    tokio_mpsc::channel(8).0,
                ));
                let hello = timeout(Duration::from_secs(2), server.event_rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
                server.handle_network(hello).await;
                let Ok(connection) = timeout(Duration::from_secs(2), outbound)
                    .await
                    .unwrap()
                    .unwrap()
                else {
                    panic!("expected an approved connection");
                };
                assert_eq!(connection.accepts_media_keys, cfg!(target_os = "macos"));
                assert_eq!(
                    server.connections[&id].accepts_media_keys,
                    cfg!(target_os = "macos")
                );
                listener_task.abort();
            })
            .await;
    }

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
