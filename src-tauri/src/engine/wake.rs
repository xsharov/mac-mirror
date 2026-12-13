use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use windows::Win32::{
    NetworkManagement::IpHelper::{GetBestInterface, GetIpNetEntry2, MIB_IPNET_ROW2},
    Networking::WinSock::{AF_INET, IN_ADDR, IN_ADDR_0, SOCKADDR_IN, SOCKADDR_INET},
};

use super::{DeviceId, Engine, diagnostics, normalize_address};

pub(super) struct WakeTarget {
    address: SocketAddr,
    local_ip: Ipv4Addr,
    hardware: [u8; 6],
    last_attempt: Option<Instant>,
}

impl WakeTarget {
    fn resolve(address: SocketAddr) -> Option<Self> {
        let IpAddr::V4(ip) = address.ip() else {
            return None;
        };
        if !ip.is_private() && !ip.is_link_local() {
            return None;
        }
        let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        route.connect(address).ok()?;
        let IpAddr::V4(local_ip) = route.local_addr().ok()?.ip() else {
            return None;
        };
        if ip == local_ip {
            return None;
        }
        let destination = u32::from_ne_bytes(ip.octets());
        let mut row = MIB_IPNET_ROW2 {
            Address: SOCKADDR_INET {
                Ipv4: SOCKADDR_IN {
                    sin_family: AF_INET,
                    sin_addr: IN_ADDR {
                        S_un: IN_ADDR_0 {
                            S_addr: destination,
                        },
                    },
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        if unsafe { GetBestInterface(destination, &mut row.InterfaceIndex) } != 0
            || unsafe { GetIpNetEntry2(&mut row) }.is_err()
            || row.PhysicalAddressLength != 6
        {
            return None;
        }
        let hardware = row.PhysicalAddress[..6].try_into().ok()?;
        if hardware == [0; 6] || row.PhysicalAddress[0] & 1 != 0 {
            return None;
        }
        Some(Self {
            address,
            local_ip,
            hardware,
            last_attempt: None,
        })
    }

    fn packet(&mut self, address: SocketAddr, now: Instant) -> Option<[u8; 102]> {
        if self.address != address
            || self
                .last_attempt
                .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(10))
        {
            return None;
        }
        self.last_attempt = Some(now);
        let mut packet = [0xff; 102];
        for chunk in packet[6..].chunks_exact_mut(6) {
            chunk.copy_from_slice(&self.hardware);
        }
        Some(packet)
    }
}

impl Engine {
    pub(super) fn remember_wake_target(&mut self, connection: DeviceId) {
        let id = self.peer_id_for_connection(connection);
        let Some(address) = self.wake_address(id) else {
            return;
        };
        if self.connections[&connection].udp_address != address {
            return;
        }
        self.wake_targets.remove(&id);
        if let Some(target) = WakeTarget::resolve(address) {
            self.wake_targets.insert(id, target);
        }
    }

    fn wake_address(&self, id: DeviceId) -> Option<SocketAddr> {
        let peer = self.settings.peer(id).filter(|peer| peer.enabled)?;
        normalize_address(&peer.address, self.settings.listen_port).ok()
    }

    pub(super) fn wake_peer(&mut self, id: DeviceId) {
        let Some(address) = self.wake_address(id) else {
            return;
        };
        let Some(target) = self.wake_targets.get_mut(&id) else {
            return;
        };
        let Some(packet) = target.packet(address, Instant::now()) else {
            return;
        };
        let source = target.local_ip;
        tokio::task::spawn_local(async move {
            let result = async {
                let socket = tokio::net::UdpSocket::bind((source, 0)).await?;
                socket.set_broadcast(true)?;
                socket.send_to(&packet, (Ipv4Addr::BROADCAST, 9)).await
            }
            .await;
            diagnostics::event(
                "input.wake_packet",
                serde_json::json!({"sent":result.is_ok()}),
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::ConfigStore,
        model::{AppSettings, Edge, PeerConfig},
    };
    use std::sync::mpsc;

    #[test]
    fn wake_packets_match_the_known_endpoint_and_are_rate_limited() {
        let address = "192.0.2.1:4242".parse().unwrap();
        let mut target = WakeTarget {
            address,
            local_ip: Ipv4Addr::LOCALHOST,
            hardware: [2, 1, 2, 3, 4, 5],
            last_attempt: None,
        };
        let now = Instant::now();
        assert!(
            target
                .packet("192.0.2.2:4242".parse().unwrap(), now)
                .is_none()
        );
        let packet = target.packet(address, now).unwrap();
        assert_eq!(&packet[..6], &[0xff; 6]);
        assert!(
            packet[6..]
                .chunks_exact(6)
                .all(|part| part == target.hardware)
        );
        assert!(
            target
                .packet(address, now + Duration::from_secs(9))
                .is_none()
        );
        assert!(
            target
                .packet(address, now + Duration::from_secs(10))
                .is_some()
        );
        assert!(WakeTarget::resolve(address).is_none());
    }

    #[tokio::test]
    async fn sleeping_peer_never_holds_input_while_disconnected() {
        let directory = tempfile::tempdir().unwrap();
        let mut peer = PeerConfig::new("192.0.2.1", Edge::Left);
        let id = peer.id;
        let settings = AppSettings {
            peers: vec![peer.clone()],
            ..Default::default()
        };
        let mut engine = Engine::unstarted(
            ConfigStore::new(directory.path().join("config.json")),
            settings,
            mpsc::channel().1,
            mpsc::channel().0,
        );
        engine.capture_handles.insert(1, id);
        engine
            .handle_capture(Ok((1, input_capture::CaptureEvent::Begin)))
            .await;
        assert!(engine.control.is_none());
        assert!(engine.snapshot.active_peer.is_none());
        engine.wake_targets.insert(
            id,
            WakeTarget {
                address: "192.0.2.1:4242".parse().unwrap(),
                local_ip: Ipv4Addr::LOCALHOST,
                hardware: [2, 1, 2, 3, 4, 5],
                last_attempt: None,
            },
        );
        peer.enabled = false;
        engine.update_peer(peer).await.unwrap();
        assert!(engine.wake_targets.is_empty());
    }
}
