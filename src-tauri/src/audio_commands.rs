use audio_mirror_wire::MediaCommand;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MicrophoneHelp {
    BlackHole,
    AudioMidi,
}

#[tauri::command]
pub fn open_microphone_setup(target: MicrophoneHelp) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("Open microphone setup on the Mac.".into());
    }
    let mut command = std::process::Command::new("/usr/bin/open");
    match target {
        MicrophoneHelp::BlackHole => command.arg("https://existential.audio/blackhole/"),
        MicrophoneHelp::AudioMidi => command.args(["-b", "com.apple.audio.AudioMIDISetup"]),
    };
    if command
        .status()
        .map_err(|error| error.to_string())?
        .success()
    {
        Ok(())
    } else {
        Err("Could not open microphone setup on this Mac.".into())
    }
}

#[cfg(windows)]
use crate::audio::ReceiverService as AudioService;
#[cfg(target_os = "macos")]
use crate::audio::SenderService as AudioService;

#[cfg(any(windows, target_os = "macos"))]
#[tauri::command]
pub fn set_microphone(
    service: tauri::State<'_, AudioService>,
    enabled: bool,
    session: Option<String>,
) -> Result<(), String> {
    service.set_microphone(enabled, session)
}

#[cfg(not(any(windows, target_os = "macos")))]
#[tauri::command]
pub fn set_microphone() -> Result<(), String> {
    Err("Microphone sharing requires Windows and macOS".to_owned())
}

#[tauri::command]
pub fn get_audio_role() -> &'static str {
    #[cfg(target_os = "macos")]
    return "sender";
    #[cfg(windows)]
    return "receiver";
    #[cfg(not(any(target_os = "macos", windows)))]
    "unsupported"
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn configure_sender(
    service: tauri::State<'_, crate::audio::SenderService>,
    host: String,
    port: String,
) {
    service.configure(&host, &port);
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn configure_sender(_host: String, _port: String) -> Result<(), String> {
    Err("audio sending is available on macOS".to_owned())
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn start_sender(
    service: tauri::State<'_, crate::audio::SenderService>,
    host: String,
    port: u16,
) -> Result<(), String> {
    service.start(&host, port)
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn start_sender(_host: String, _port: u16) -> Result<(), String> {
    Err("audio sending is available on macOS".to_owned())
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn stop_sender(service: tauri::State<'_, crate::audio::SenderService>) -> Result<(), String> {
    service.stop()
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn stop_sender() -> Result<(), String> {
    Err("audio sending is available on macOS".to_owned())
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn get_sender_snapshot(
    service: tauri::State<'_, crate::audio::SenderService>,
    inspect_microphone: Option<bool>,
) -> crate::audio::SenderSnapshot {
    service.snapshot(inspect_microphone.unwrap_or(false))
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn get_sender_snapshot() -> Result<(), String> {
    Err("audio sending is available on macOS".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn start_receiver(
    service: tauri::State<'_, crate::audio::ReceiverService>,
    port: u16,
    buffer_milliseconds: u16,
) -> Result<(), String> {
    service.start(port, buffer_milliseconds)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn start_receiver(_port: u16, _buffer_milliseconds: u16) -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn stop_receiver(
    service: tauri::State<'_, crate::audio::ReceiverService>,
) -> Result<(), String> {
    service.stop()
}

#[cfg(not(windows))]
#[tauri::command]
pub fn stop_receiver() -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn get_receiver_snapshot(
    service: tauri::State<'_, crate::audio::ReceiverService>,
) -> crate::audio::ReceiverSnapshot {
    service.snapshot()
}

#[cfg(not(windows))]
#[tauri::command]
pub fn get_receiver_snapshot() -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn approve_audio_peer(
    service: tauri::State<'_, crate::audio::ReceiverService>,
    ip: String,
) -> Result<(), String> {
    service.approve(&ip)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn approve_audio_peer(_ip: String) -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn deny_audio_peer(
    service: tauri::State<'_, crate::audio::ReceiverService>,
    ip: String,
) -> Result<(), String> {
    service.deny(&ip)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn deny_audio_peer(_ip: String) -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn forget_audio_peer(
    service: tauri::State<'_, crate::audio::ReceiverService>,
    ip: String,
) -> Result<(), String> {
    service.forget(&ip)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn forget_audio_peer(_ip: String) -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn set_receiver_volume(
    service: tauri::State<'_, crate::audio::ReceiverService>,
    volume_percent: u32,
) -> Result<(), String> {
    service.set_volume(volume_percent)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn set_receiver_volume(_volume_percent: u32) -> Result<(), String> {
    Err("audio receiving is available on Windows".to_owned())
}

#[cfg(windows)]
#[tauri::command]
pub fn send_media_command(
    service: tauri::State<'_, crate::audio::ReceiverService>,
    command: MediaCommand,
) -> Result<(), String> {
    service.send_media_command(command)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn send_media_command(_command: MediaCommand) -> Result<(), String> {
    Err("media controls are available on Windows".to_owned())
}
