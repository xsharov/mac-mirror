mod audio;
mod audio_commands;
mod clipboard;
mod config;
mod diagnostics;
mod engine;
mod file_bridge;
mod file_tasks;
mod file_transfer;
#[cfg(target_os = "macos")]
mod input_source;
mod model;
mod monitor;
#[cfg(target_os = "macos")]
mod pasteboard;
mod permissions;
mod protocol;
mod startup;
mod tray;
mod universal_control;
mod updates;

use engine::{EngineHandle, EngineSnapshot};
use model::{ClipboardShortcuts, DeviceId, Edge, PeerConfig};
use serde::Deserialize;
use tauri::{Manager, RunEvent};

struct AppState {
    engine: EngineHandle,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddPeerRequest {
    address: String,
    #[serde(default)]
    name: String,
    edge: Edge,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePeerRequest {
    id: DeviceId,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    edge: Option<Edge>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "present_field")]
    monitor_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present_field")]
    local_source: Option<Option<u16>>,
    #[serde(default, deserialize_with = "present_field")]
    remote_source: Option<Option<u16>>,
}

fn present_field<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SettingsRequest {
    device_name: String,
    listen_port: u16,
    clipboard_enabled: bool,
    #[serde(default)]
    clipboard_shortcuts: ClipboardShortcuts,
    #[serde(default)]
    swap_command_control: bool,
    #[serde(default = "enabled_by_default")]
    windows_layout_switch: bool,
    #[serde(default = "enabled_by_default")]
    linear_mouse_movement: bool,
    #[serde(default = "enabled_by_default")]
    predict_mouse_movement: bool,
    #[serde(default)]
    bluetooth_mouse: bool,
    #[serde(default)]
    bluetooth_keyboard: bool,
    #[serde(default)]
    mirror_media_keys: bool,
    #[serde(default)]
    windows_text_shortcuts: bool,
    #[serde(default)]
    windows_russian_layout: bool,
}

fn enabled_by_default() -> bool {
    true
}

#[tauri::command]
async fn get_snapshot(state: tauri::State<'_, AppState>) -> Result<EngineSnapshot, String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.request(engine::EngineCommand::GetSnapshot))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn add_peer(
    request: AddPeerRequest,
    state: tauri::State<'_, AppState>,
) -> Result<DeviceId, String> {
    let mut peer = PeerConfig::new(request.address.trim(), request.edge);
    peer.name = request.name.trim().to_owned();
    state
        .engine
        .request(|reply| engine::EngineCommand::AddPeer(peer, reply))?
}

#[tauri::command]
fn update_peer(
    request: UpdatePeerRequest,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let snapshot = state.engine.request(engine::EngineCommand::GetSnapshot)?;
    let mut peer = snapshot
        .settings
        .peer(request.id)
        .cloned()
        .ok_or("peer not found")?;
    if let Some(name) = request.name {
        peer.name = name.trim().to_owned();
    }
    if let Some(address) = request.address {
        peer.address = address.trim().to_owned();
    }
    if let Some(edge) = request.edge {
        peer.edge = edge;
    }
    if let Some(enabled) = request.enabled {
        peer.enabled = enabled;
    }
    if let Some(monitor_id) = request.monitor_id {
        peer.monitor_id = monitor_id.filter(|id| !id.trim().is_empty());
    }
    if let Some(source) = request.local_source {
        peer.local_source = source.map(u32::from);
    }
    if let Some(source) = request.remote_source {
        peer.remote_source = source.map(u32::from);
    }
    state
        .engine
        .request(|reply| engine::EngineCommand::UpdatePeer(peer, reply))?
}

#[tauri::command]
fn remove_peer(id: DeviceId, state: tauri::State<'_, AppState>) -> Result<(), String> {
    state
        .engine
        .request(|reply| engine::EngineCommand::RemovePeer(id, reply))?
}

#[tauri::command]
fn approve_connection(
    request_id: uuid::Uuid,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    state
        .engine
        .request(|reply| engine::EngineCommand::Approve(request_id, reply))?
}

#[tauri::command]
fn reject_connection(
    request_id: uuid::Uuid,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    state
        .engine
        .request(|reply| engine::EngineCommand::Reject(request_id, reply))?
}

#[tauri::command]
fn update_settings(
    request: SettingsRequest,
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    state
        .engine
        .request(|reply| engine::EngineCommand::UpdateSettings(request, reply))??;
    state.engine.shutdown_and_wait()?;
    app.restart()
}

#[tauri::command]
async fn release_capture(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.request(engine::EngineCommand::Release))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn cancel_file_transfer(
    transfer_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    state
        .engine
        .request(|reply| engine::EngineCommand::CancelFileTransfer(transfer_id, reply))?
}

#[tauri::command]
async fn open_file_shelf(
    transfer_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine.request(|reply| engine::EngineCommand::OpenFileShelf(transfer_id, reply))
    })
    .await
    .map_err(|error| error.to_string())??
}

#[tauri::command]
fn request_permissions(permission: permissions::Permission) -> permissions::PermissionState {
    permissions::request(permission)
}

#[tauri::command]
fn get_permissions() -> permissions::PermissionState {
    permissions::state()
}

#[tauri::command]
async fn list_monitors() -> Result<Vec<monitor::MonitorInfo>, String> {
    tauri::async_runtime::spawn_blocking(monitor::list_monitors)
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn set_monitor_input(monitor_id: String, source: u16) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || monitor::set_input(&monitor_id, source))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn get_monitor_input(monitor_id: String) -> Result<u16, String> {
    tauri::async_runtime::spawn_blocking(move || monitor::get_input(&monitor_id))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[tauri::command]
async fn toggle_monitor_input(monitor_id: String, first: u16, second: u16) -> Result<u16, String> {
    tauri::async_runtime::spawn_blocking(move || monitor::toggle_input(&monitor_id, first, second))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn open_donation() -> Result<(), String> {
    const URL: &str = "https://t.me/tribute/app?startapp=dOec";

    #[cfg(windows)]
    {
        use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        use windows::core::{HSTRING, w};

        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(URL),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        let code = result.0 as isize;
        if code <= 32 {
            return Err(format!(
                "Could not open the donation page (Windows error {code})."
            ));
        }
    }

    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        let opener = "/usr/bin/open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        let status = std::process::Command::new(opener)
            .arg(URL)
            .status()
            .map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("Could not open the donation page ({status})."));
        }
    }
    Ok(())
}

pub fn run() {
    #[cfg(target_os = "macos")]
    if std::env::args_os().any(|arg| arg == "--login-window") {
        if let Err(error) = engine::boot::run() {
            eprintln!("Mac Mirror login receiver: {error}");
            std::process::exit(1);
        }
        return;
    }
    let builder = tauri::Builder::default();
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, arguments, _| {
        if arguments.iter().any(|argument| argument == "--quit") {
            app.exit(0);
        } else {
            tray::show_main_window(app);
        }
    }));
    #[cfg(windows)]
    let builder = builder.plugin(tauri_plugin_autostart::init(
        tauri_plugin_autostart::MacosLauncher::LaunchAgent,
        Some(vec!["--minimized"]),
    ));
    #[cfg(any(windows, target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    let app = builder
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            open_donation,
            updates::check_app_update,
            updates::install_app_update,
            diagnostics::get_input_diagnostics,
            diagnostics::wifi::check_input_wifi,
            diagnostics::save_input_diagnostics,
            diagnostics::open_input_diagnostics_folder,
            add_peer,
            update_peer,
            remove_peer,
            approve_connection,
            reject_connection,
            update_settings,
            release_capture,
            cancel_file_transfer,
            open_file_shelf,
            request_permissions,
            get_permissions,
            permissions::open_permission_settings,
            list_monitors,
            set_monitor_input,
            get_monitor_input,
            toggle_monitor_input,
            startup::get_startup_state,
            startup::set_startup_enabled,
            startup::copy_login_code,
            startup::open_startup_settings,
            startup::has_login_pairing,
            startup::set_login_pairing,
            universal_control::get_universal_control_state,
            universal_control::set_universal_control_enabled,
            audio_commands::get_audio_role,
            audio_commands::configure_sender,
            audio_commands::start_sender,
            audio_commands::stop_sender,
            audio_commands::get_sender_snapshot,
            audio_commands::start_receiver,
            audio_commands::stop_receiver,
            audio_commands::get_receiver_snapshot,
            audio_commands::approve_audio_peer,
            audio_commands::deny_audio_peer,
            audio_commands::forget_audio_peer,
            audio_commands::set_receiver_volume,
            audio_commands::set_microphone,
            audio_commands::open_microphone_setup,
            audio_commands::send_media_command
        ])
        .setup(|app| {
            if let Ok(directory) = app.path().app_log_dir() {
                diagnostics::initialize(directory);
            }
            let mut store = config::ConfigStore::at_default_location()?;
            let settings = store.load_or_create()?;
            #[cfg(target_os = "macos")]
            if settings.windows_russian_layout {
                input_source::start();
            }
            let recovering = store.recovery_notice().is_some();
            let engine = EngineHandle::start(store, settings)?;
            app.manage(AppState { engine });
            let bridge_result = app.state::<AppState>().engine.request(|reply| {
                engine::EngineCommand::AttachFileBridge(app.handle().clone(), reply)
            });
            if let Ok(Err(error)) | Err(error) = bridge_result {
                log::error!("file bridge unavailable: {error}");
            }
            #[cfg(target_os = "macos")]
            {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                app.set_dock_visibility(false);
                app.manage(audio::SenderService::new());
            }
            #[cfg(windows)]
            {
                let data_directory = app
                    .path()
                    .app_local_data_dir()
                    .map_err(|error| format!("could not locate app data directory: {error}"))?;
                let service = audio::ReceiverService::new(
                    data_directory.join("allowed-audio-peers.txt"),
                    data_directory.join("audio-receiver-settings.txt"),
                );
                if let Err(error) = service.start_last() {
                    service.set_start_error(error);
                }
                app.manage(service);
            }
            #[cfg(target_os = "macos")]
            if let Ok(resources) = app.path().resource_dir() {
                let m1ddc = resources.join("m1ddc");
                if m1ddc.is_file() {
                    monitor::configure_m1ddc_path(m1ddc);
                }
            }
            tray::install(app)?;
            if let Some(window) = app.get_webview_window("main") {
                if !recovering && startup::minimized() {
                    let _ = window.hide();
                } else {
                    let _ = window.show();
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main"
                && let tauri::WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("tauri application");
    app.run(|app, event| {
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
            shutdown_application(app);
        }
    });
}

fn shutdown_application(app: &tauri::AppHandle) {
    tray::stop_audio(app);
    if let Some(state) = app.try_state::<AppState>() {
        let _ = state.engine.shutdown_and_wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn monitor_patch_distinguishes_cleared_values_from_omitted_fields() {
        let id = DeviceId::new();
        let patch: UpdatePeerRequest = serde_json::from_value(json!({
            "id": id, "localSource": null, "remoteSource": 0
        }))
        .unwrap();
        assert_eq!(patch.local_source, Some(None));
        assert_eq!(patch.remote_source, Some(Some(0)));
        assert_eq!(patch.monitor_id, None);
        assert!(
            serde_json::from_value::<UpdatePeerRequest>(json!({
                "id": id, "remoteSource": 65536
            }))
            .is_err()
        );
    }
}
