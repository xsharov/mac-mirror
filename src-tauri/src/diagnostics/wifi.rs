use serde::Serialize;

#[cfg(any(target_os = "macos", test))]
mod analysis;
#[cfg(any(target_os = "macos", test))]
mod system_log;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Check {
    checked_ms: u64,
    since_ms: u64,
    motion_intervals: u64,
    delays: u64,
    dragging: u64,
    before_socket: u64,
    kernel_measured: u64,
    longest_us: u64,
    longest_at_ms: Option<u64>,
    overlaps: u64,
    incoming_overlaps: u64,
    periods: Vec<Period>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Period {
    from_ms: u64,
    until_ms: u64,
    incoming_universal_control: bool,
    local_universal_control: bool,
    delays: u64,
}

#[tauri::command]
pub(crate) async fn check_input_wifi() -> Result<Check, String> {
    #[cfg(target_os = "macos")]
    {
        static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = BUSY
            .try_lock()
            .map_err(|_| "A Wi-Fi check is already running.")?;
        tauri::async_runtime::spawn_blocking(|| {
            let now = super::unix_ms() as u64;
            let window = {
                let mut history = super::history().lock().unwrap_or_else(|e| e.into_inner());
                history.wifi_check = None;
                analysis::Window::collect(&history.records, now)
            };
            let markers = if window.has_activity() {
                system_log::read()?
            } else {
                Vec::new()
            };
            let check = window.compare(markers);
            super::history()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .wifi_check = Some(check.clone());
            Ok(check)
        })
        .await
        .map_err(|_| "The Wi-Fi check could not finish.".to_string())?
    }
    #[cfg(not(target_os = "macos"))]
    Err("Wi-Fi diagnostics are available only on macOS.".into())
}
