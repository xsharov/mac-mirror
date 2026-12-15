use std::{io, net::IpAddr, sync::Arc};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::timeout,
};

use super::{
    super::{
        AdmissionLimiter, CONNECT_TIMEOUT, PEER_STALE_AFTER, PROTOCOL_VERSION, WireMessage,
        protocol,
    },
    channel::{Channel, Key, Packet},
};
use crate::{model::Edge, protocol::InputEvent};

pub(super) trait Target {
    fn enter(&mut self, edge: Edge);
    fn input(&mut self, event: InputEvent) -> Result<bool, String>;
    fn release(&mut self);
}

pub(super) async fn serve<T: Target + 'static>(
    listener: TcpListener,
    key: Key,
    create: impl Fn() -> Option<T> + Clone + 'static,
) -> io::Result<()> {
    let limiter = AdmissionLimiter::default();
    let seat = Arc::new(Semaphore::new(1));
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            Some(_) = clients.join_next(), if !clients.is_empty() => {}
            accepted = listener.accept() => {
                let (stream, address) = accepted?;
                let IpAddr::V4(ip) = address.ip() else { continue };
                if !ip.is_private() && !ip.is_link_local() && !ip.is_loopback() {
                    continue;
                }
                let Some(permit) = limiter.try_acquire(address.ip()) else { continue };
                let create = create.clone();
                let seat = seat.clone();
                clients.spawn_local(async move {
                    let _permit = permit;
                    let _ = session(stream, &key, seat, create).await;
                });
            }
        }
    }
}

async fn authenticate(stream: &mut TcpStream, key: &Key) -> Option<Channel> {
    let frame = protocol::read_peer_handshake(stream).await.ok()??;
    if !matches!(
        frame.message,
        WireMessage::Hello {
            version: PROTOCOL_VERSION,
            udp_port: 1..,
            ..
        }
    ) {
        return None;
    }
    protocol::write_awaiting_login(stream).await.ok()?;
    Channel::handshake(stream, key, false).await.ok()
}

struct Input<T: Target>(T);

impl<T: Target> Drop for Input<T> {
    fn drop(&mut self) {
        self.0.release();
    }
}

async fn session<T: Target>(
    mut stream: TcpStream,
    key: &Key,
    seat: Arc<Semaphore>,
    create: impl Fn() -> Option<T>,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let Some(channel) = timeout(CONNECT_TIMEOUT, authenticate(&mut stream, key)).await? else {
        return Ok(());
    };
    let Ok(_seat) = seat.try_acquire_owned() else {
        return channel.send(&mut stream, Packet::Unavailable).await;
    };
    let Some(mut target) = create().map(Input) else {
        return channel.send(&mut stream, Packet::Unavailable).await;
    };
    let mut active = None;
    channel.send(&mut stream, Packet::Ready).await?;
    loop {
        let reply = match timeout(PEER_STALE_AFTER, channel.read(&mut stream)).await?? {
            Packet::Ping(nonce) => Packet::Pong(nonce),
            Packet::Enter(id, edge) => {
                target.0.release();
                target.0.enter(edge);
                active = Some(id);
                Packet::Ack(id)
            }
            Packet::Input(id, event) if active == Some(id) && event.is_finite() => {
                if !target.0.input(event).map_err(io::Error::other)? {
                    continue;
                }
                target.0.release();
                active = None;
                Packet::Leave(id)
            }
            Packet::Leave(id) if active == Some(id) => {
                target.0.release();
                active = None;
                continue;
            }
            Packet::Input(..) | Packet::Leave(_) => continue,
            _ => return Ok(()),
        };
        timeout(CONNECT_TIMEOUT, channel.send(&mut stream, reply)).await??;
    }
}
