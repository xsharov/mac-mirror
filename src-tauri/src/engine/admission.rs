use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
};

pub(super) const MAX_PRECONNECTIONS: usize = 64;
pub(super) const MAX_PRECONNECTIONS_PER_IP: usize = 16;
pub(super) const MAX_PENDING_APPROVALS: usize = 16;
pub(super) const MAX_PENDING_APPROVALS_PER_IP: usize = 2;

#[derive(Clone, Default)]
pub(super) struct AdmissionLimiter(Arc<Mutex<AdmissionState>>);

#[derive(Default)]
struct AdmissionState {
    total: usize,
    by_ip: HashMap<IpAddr, usize>,
}

pub(super) struct AdmissionPermit {
    limiter: AdmissionLimiter,
    ip: IpAddr,
}

impl AdmissionLimiter {
    pub(super) fn try_acquire(&self, ip: IpAddr) -> Option<AdmissionPermit> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.total >= MAX_PRECONNECTIONS
            || state.by_ip.get(&ip).copied().unwrap_or_default() >= MAX_PRECONNECTIONS_PER_IP
        {
            return None;
        }
        state.total += 1;
        *state.by_ip.entry(ip).or_default() += 1;
        Some(AdmissionPermit {
            limiter: self.clone(),
            ip,
        })
    }
}

impl Drop for AdmissionPermit {
    fn drop(&mut self) {
        let mut state = self
            .limiter
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.total -= 1;
        if let Some(count) = state.by_ip.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                state.by_ip.remove(&self.ip);
            }
        }
    }
}

pub(super) fn pending_has_capacity(peers: impl Iterator<Item = IpAddr>, source: IpAddr) -> bool {
    let mut total = 0;
    let mut from_source = 0;
    for ip in peers {
        total += 1;
        from_source += usize::from(ip == source);
        if total >= MAX_PENDING_APPROVALS || from_source >= MAX_PENDING_APPROVALS_PER_IP {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn address(index: u8) -> IpAddr {
        Ipv4Addr::new(192, 0, 2, index).into()
    }

    #[test]
    fn admission_bounds_global_and_per_source_state_and_releases_slots() {
        let limiter = AdmissionLimiter::default();
        let mut permits = Vec::new();
        for index in 0..4 {
            for _ in 0..MAX_PRECONNECTIONS_PER_IP {
                permits.push(limiter.try_acquire(address(index)).unwrap());
            }
            assert!(limiter.try_acquire(address(index)).is_none());
        }
        assert!(limiter.try_acquire(address(4)).is_none());
        permits.pop();
        assert!(limiter.try_acquire(address(4)).is_some());
        drop(permits);
        let state = limiter.0.lock().unwrap();
        assert_eq!(state.total, 0);
        assert!(state.by_ip.is_empty());
    }

    #[test]
    fn pending_approvals_have_separate_global_and_source_limits() {
        assert!(pending_has_capacity(std::iter::empty(), address(1)));
        assert!(pending_has_capacity([address(1)].into_iter(), address(1)));
        assert!(!pending_has_capacity(
            [address(1), address(1)].into_iter(),
            address(1)
        ));
        assert!(!pending_has_capacity(
            (0..MAX_PENDING_APPROVALS as u8).map(address),
            address(99)
        ));
        assert!(pending_has_capacity(
            (0..MAX_PENDING_APPROVALS as u8 - 1).map(address),
            address(99)
        ));
    }
}
