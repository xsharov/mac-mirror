use std::{
    io,
    mem::{size_of, size_of_val},
    net::{Ipv4Addr, SocketAddr},
    os::fd::AsRawFd,
    time::Duration,
};
use tokio::{io::Interest, net::UdpSocket};

const SCM_TIMESTAMP_MONOTONIC: libc::c_int = 0x04;

struct Clock {
    numer: u32,
    denom: u32,
}

impl Clock {
    #[allow(deprecated)]
    fn enable(socket: &UdpSocket) -> Option<Self> {
        if !socket.local_addr().ok()?.is_ipv4() {
            return None;
        }
        let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
        if unsafe { libc::mach_timebase_info(&mut info) } != 0 || info.denom == 0 || info.numer == 0
        {
            return None;
        }
        let enabled: libc::c_int = 1;
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_TIMESTAMP_MONOTONIC,
                std::ptr::from_ref(&enabled).cast(),
                size_of_val(&enabled) as libc::socklen_t,
            )
        };
        (result == 0).then_some(Self {
            numer: info.numer,
            denom: info.denom,
        })
    }

    fn elapsed(&self, stamp: u64, now: u64) -> Option<Duration> {
        let ticks = now.checked_sub(stamp)?;
        let nanos = u128::from(ticks) * u128::from(self.numer) / u128::from(self.denom);
        Some(Duration::from_nanos(u64::try_from(nanos).ok()?))
    }

    #[allow(deprecated)]
    fn read(&self, socket: &UdpSocket, buffer: &mut [u8]) -> io::Result<Packet> {
        let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
        let mut control = [0u64; 16];
        let mut iov = libc::iovec {
            iov_base: buffer.as_mut_ptr().cast(),
            iov_len: buffer.len(),
        };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_name = std::ptr::from_mut(&mut addr).cast();
        msg.msg_namelen = size_of_val(&addr) as libc::socklen_t;
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = size_of_val(&control) as libc::socklen_t;
        let len = unsafe { libc::recvmsg(socket.as_raw_fd(), &mut msg, 0) };
        if len < 0 {
            return Err(io::Error::last_os_error());
        }
        let now = unsafe { libc::mach_absolute_time() };
        let peer = SocketAddr::from((
            Ipv4Addr::from(addr.sin_addr.s_addr.to_ne_bytes()),
            u16::from_be(addr.sin_port),
        ));
        let mut delay = None;
        if msg.msg_flags & libc::MSG_CTRUNC == 0 {
            let mut header = unsafe { libc::CMSG_FIRSTHDR(&msg) };
            while !header.is_null() {
                let item = unsafe { &*header };
                if item.cmsg_level == libc::SOL_SOCKET
                    && item.cmsg_type == SCM_TIMESTAMP_MONOTONIC
                    && item.cmsg_len == unsafe { libc::CMSG_LEN(size_of::<u64>() as _) }
                {
                    let stamp = unsafe { libc::CMSG_DATA(header).cast::<u64>().read_unaligned() };
                    delay = self.elapsed(stamp, now);
                    break;
                }
                header = unsafe { libc::CMSG_NXTHDR(&msg, header) };
            }
        }
        Ok((len as usize, peer, delay))
    }
}

type Packet = (usize, SocketAddr, Option<Duration>);

pub(super) struct Receiver<'a> {
    socket: &'a UdpSocket,
    clock: Option<Clock>,
}

impl<'a> Receiver<'a> {
    pub(super) fn new(socket: &'a UdpSocket) -> Self {
        Self {
            socket,
            clock: Clock::enable(socket),
        }
    }

    pub(super) async fn recv(&self, buffer: &mut [u8]) -> io::Result<Packet> {
        if let Some(clock) = &self.clock {
            self.socket
                .async_io(Interest::READABLE, || clock.read(self.socket, buffer))
                .await
        } else {
            let (len, peer) = self.socket.recv_from(buffer).await?;
            Ok((len, peer, None))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_elapsed_mach_ticks_without_subtracting_wall_clocks() {
        let clock = Clock {
            numer: 125,
            denom: 3,
        };
        assert_eq!(clock.elapsed(3000, 27000), Some(Duration::from_millis(1)));
        assert_eq!(clock.elapsed(4000, 3999), None);
    }

    #[tokio::test]
    async fn packet_keeps_its_peer_and_kernel_arrival_across_a_reader_pause() {
        let rx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let tx = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut input = Receiver::new(&rx);
        let mut buffer = [0; 64];
        for timed in [true, false] {
            if !timed {
                input.clock = None;
            }
            tx.send_to(b"motion", rx.local_addr().unwrap())
                .await
                .unwrap();
            rx.readable().await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let (len, peer, wait) =
                tokio::time::timeout(Duration::from_secs(2), input.recv(&mut buffer))
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(peer, tx.local_addr().unwrap());
            assert_eq!(&buffer[..len], b"motion");
            if timed {
                assert!(wait.unwrap() >= Duration::from_millis(15));
            } else {
                assert!(wait.is_none());
            }
        }
    }
}
