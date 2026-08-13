async fn next_capture(
    capture: &mut Option<InputCapture>,
) -> Option<Result<(CaptureHandle, CaptureEvent), input_capture::CaptureError>> {
    match capture {
        Some(capture) => capture.next().await,
        None => std::future::pending().await,
    }
}

fn start_monitor_worker() -> Sender<(String, u16)> {
    let (tx, rx) = mpsc::channel::<(String, u16)>();
    let _ = thread::Builder::new()
        .name("lan-mouse-monitor".to_owned())
        .spawn(move || {
            while let Ok((monitor_id, source)) = rx.recv() {
                if let Err(error) = monitor::set_input(&monitor_id, source) {
                    log::warn!("monitor input switch failed: {error}");
                }
            }
        });
    tx
}

fn normalize_address(address: &str, default_port: u16) -> Result<SocketAddr, String> {
    if let Ok(address) = address.parse() {
        return Ok(address);
    }
    let ip: IpAddr = address
        .parse()
        .map_err(|_| "peer address must be a numeric LAN IP or IP:port")?;
    Ok(SocketAddr::new(ip, default_port))
}

fn local_addresses() -> Vec<String> {
    let mut addresses = HashSet::new();
    if let Ok(ip) = local_ip_address::local_ip() {
        addresses.insert(ip.to_string());
    }
    if let Ok(map) = local_ip_address::list_afinet_netifas() {
        addresses.extend(map.into_iter().map(|(_, ip)| ip.to_string()));
    }
    let mut addresses = addresses.into_iter().collect::<Vec<_>>();
    addresses.sort();
    addresses
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn to_capture_edge(edge: Edge) -> input_capture::Position {
    match edge {
        Edge::Left => input_capture::Position::Left,
        Edge::Right => input_capture::Position::Right,
        Edge::Top => input_capture::Position::Top,
        Edge::Bottom => input_capture::Position::Bottom,
    }
}

#[cfg(windows)]
fn platform_capture_backend() -> Option<input_capture::Backend> {
    Some(input_capture::Backend::Windows)
}
#[cfg(target_os = "macos")]
fn platform_capture_backend() -> Option<input_capture::Backend> {
    Some(input_capture::Backend::MacOs)
}
#[cfg(not(any(windows, target_os = "macos")))]
fn platform_capture_backend() -> Option<input_capture::Backend> {
    Some(input_capture::Backend::Dummy)
}

#[cfg(windows)]
fn platform_emulation_backend() -> Option<input_emulation::Backend> {
    Some(input_emulation::Backend::Windows)
}
#[cfg(target_os = "macos")]
fn platform_emulation_backend() -> Option<input_emulation::Backend> {
    Some(input_emulation::Backend::MacOs)
}
#[cfg(not(any(windows, target_os = "macos")))]
fn platform_emulation_backend() -> Option<input_emulation::Backend> {
    Some(input_emulation::Backend::Dummy)
}
