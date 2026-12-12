use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct PeerAllowlist {
    path: PathBuf,
    state: Mutex<AllowlistState>,
}

struct AllowlistState {
    allowed: BTreeSet<Ipv4Addr>,
    denied_until_restart: HashSet<Ipv4Addr>,
    pending: Option<Ipv4Addr>,
}

impl PeerAllowlist {
    pub fn load(path: PathBuf) -> Self {
        let allowed = fs::read_to_string(&path)
            .ok()
            .into_iter()
            .flat_map(|contents| {
                contents
                    .lines()
                    .filter_map(|line| line.trim().parse::<Ipv4Addr>().ok())
                    .collect::<Vec<_>>()
            })
            .collect();
        Self {
            path,
            state: Mutex::new(AllowlistState {
                allowed,
                denied_until_restart: HashSet::new(),
                pending: None,
            }),
        }
    }

    pub fn begin_session(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.denied_until_restart.clear();
        state.pending = None;
    }

    pub fn accepts_or_requests(&self, ip: Ipv4Addr) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.allowed.contains(&ip) {
            return true;
        }
        if state.pending.is_none() && !state.denied_until_restart.contains(&ip) {
            state.pending = Some(ip);
        }
        false
    }

    pub fn approve(&self, ip: Ipv4Addr) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.pending != Some(ip) {
            return Err("audio request no longer exists".to_owned());
        }
        let mut allowed = state.allowed.clone();
        allowed.insert(ip);
        save(&self.path, &allowed)?;
        state.allowed = allowed;
        state.denied_until_restart.remove(&ip);
        state.pending = None;
        Ok(())
    }

    pub fn deny(&self, ip: Ipv4Addr) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.denied_until_restart.insert(ip);
        if state.pending == Some(ip) {
            state.pending = None;
        }
    }

    pub fn forget(&self, ip: Ipv4Addr) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let mut allowed = state.allowed.clone();
        allowed.remove(&ip);
        save(&self.path, &allowed)?;
        state.allowed = allowed;
        Ok(())
    }

    pub fn snapshot(&self) -> (Option<Ipv4Addr>, Vec<Ipv4Addr>) {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        (state.pending, state.allowed.iter().copied().collect())
    }
}

fn save(path: &Path, allowed: &BTreeSet<Ipv4Addr>) -> Result<(), String> {
    let mut contents = allowed
        .iter()
        .map(Ipv4Addr::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    if !contents.is_empty() {
        contents.push('\n');
    }
    crate::config::write_atomic(path, contents.as_bytes())
        .map_err(|error| format!("could not save allowed sender addresses: {error}"))
}
