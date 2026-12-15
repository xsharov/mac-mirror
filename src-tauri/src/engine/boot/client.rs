use super::{
    super::{
        CONNECT_TIMEOUT, CONTROL_QUEUE, ConnectError, Connection, ConnectionTasks, DeviceId,
        NetworkEvent, SessionId, WireMessage,
    },
    channel::{Channel, Key, Packet},
};
use std::net::SocketAddr;
use tokio::{net::TcpStream, sync::mpsc, task::spawn_local, time::timeout};

pub(in crate::engine) async fn connect(
    mut socket: TcpStream,
    id: DeviceId,
    address: SocketAddr,
    events: mpsc::Sender<NetworkEvent>,
    key: Key,
) -> Result<Connection, ConnectError> {
    let setup = async {
        let channel = Channel::handshake(&mut socket, &key, true).await?;
        let ready = channel.read(&mut socket).await?;
        Ok::<_, std::io::Error>((channel, ready))
    };
    let (channel, ready) = timeout(CONNECT_TIMEOUT, setup)
        .await
        .map_err(|_| ConnectError::Failed("Mac login handshake timed out.".into()))?
        .map_err(|_| {
            ConnectError::Failed(
                "Cannot verify the Mac login screen. Check the pairing code.".into(),
            )
        })?;
    if ready != Packet::Ready {
        return Err(ConnectError::Failed(
            "Mac login input is busy or missing Accessibility access.".into(),
        ));
    }
    let session_id = rand::random();
    let (control_tx, mut outgoing) = mpsc::channel(CONTROL_QUEUE);
    let (mut reader, mut writer) = socket.into_split();
    let incoming = channel.clone();
    let received = events.clone();
    let reader = spawn_local(async move {
        while let Ok(packet) = incoming.read(&mut reader).await {
            let message = match packet {
                Packet::Pong(nonce) => WireMessage::Pong { nonce },
                Packet::Leave(transfer_id) => WireMessage::Leave {
                    session_id,
                    transfer_id,
                },
                Packet::Ack(transfer_id) => WireMessage::Ack {
                    session_id,
                    transfer_id,
                },
                _ => break,
            };
            if received
                .send(NetworkEvent::Wire(id, session_id, message))
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = received.send(closed(id, session_id)).await;
    });
    let writer = spawn_local(async move {
        while let Some(message) = outgoing.recv().await {
            let Some(packet) = outgoing_packet(message) else {
                continue;
            };
            if !matches!(
                timeout(CONNECT_TIMEOUT, channel.send(&mut writer, packet)).await,
                Ok(Ok(()))
            ) {
                let _ = events.send(closed(id, session_id)).await;
                break;
            }
        }
    });
    Ok(Connection {
        login_only: true,
        bluetooth: None,
        key_id: id,
        remote_device_id: id,
        remote_device_name: "Mac login screen".into(),
        accepts_media_keys: false,
        outbound: true,
        address,
        udp_address: address,
        session_id,
        control_tx,
        control_failed: std::cell::Cell::new(false),
        _tasks: ConnectionTasks {
            reader: reader.abort_handle(),
            writer: writer.abort_handle(),
        },
        last_seen: std::time::Instant::now(),
    })
}

fn closed(id: DeviceId, session: SessionId) -> NetworkEvent {
    NetworkEvent::Disconnected(id, session, "Mac login screen disconnected".into())
}

pub(super) fn outgoing_packet(message: WireMessage) -> Option<Packet> {
    Some(match message {
        WireMessage::Enter {
            transfer_id, edge, ..
        } => Packet::Enter(transfer_id, edge),
        WireMessage::Leave { transfer_id, .. } => Packet::Leave(transfer_id),
        WireMessage::Ping { nonce } => Packet::Ping(nonce),
        WireMessage::Input {
            transfer_id, event, ..
        } => Packet::Input(transfer_id, event),
        _ => return None,
    })
}
