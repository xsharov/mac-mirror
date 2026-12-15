use super::StartupState;
use crate::{AppState, engine::EngineCommand};
use std::{
    ffi::{CStr, c_char},
    fs,
    path::Path,
    process::Command,
    sync::Mutex,
};
use tauri::{AppHandle, Manager};

const PLIST: &str = "/Library/LaunchAgents/local.macmirror.desktop.boot.plist";
pub(crate) const DIRECTORY: &str = "/Library/Application Support/local.macmirror.desktop";
const INSTALLER: &str = include_str!("../../macos/login-agent.sh");
const AUTHORIZE: &str = r#"on run argv
    set cmd to "/bin/sh -c " & quoted form of (item 1 of argv) & " mac-mirror " & quoted form of (item 2 of argv) & " " & quoted form of (item 3 of argv)
    return do shell script cmd with prompt "Mac Mirror needs permission to change mouse and keyboard access at the macOS login screen." with administrator privileges
end run"#;
static CHANGING: Mutex<()> = Mutex::new(());

unsafe extern "C" {
    fn mm_startup_status() -> i32;
    fn mm_startup_set(enabled: bool, message: *mut c_char, capacity: usize) -> bool;
    fn mm_startup_open_settings();
    fn mm_agent_requires_approval() -> bool;
    fn mm_launched_at_login() -> bool;
    pub(crate) fn mm_console_has_user() -> bool;
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LoginState {
    at_login: bool,
    approval_required: bool,
    update_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

pub(super) fn open_settings() {
    unsafe { mm_startup_open_settings() }
}

pub(crate) fn launched_at_login() -> bool {
    unsafe { mm_launched_at_login() }
}

fn listen_port(app: &AppHandle) -> Result<u16, String> {
    let snapshot = app
        .state::<AppState>()
        .engine
        .request(EngineCommand::GetSnapshot)?;
    Ok(snapshot.settings.listen_port)
}

pub(super) fn state(app: &AppHandle, code: Option<String>) -> Result<StartupState, String> {
    let enabled = Path::new(PLIST).is_file();
    let login = unsafe { mm_startup_status() };
    let marker = |name| fs::read_to_string(Path::new(DIRECTORY).join(name)).unwrap_or_default();
    let update_required = enabled
        && (marker("port").trim() != listen_port(app)?.to_string()
            || marker("version").trim() != env!("CARGO_PKG_VERSION")
            || !Path::new(DIRECTORY).join("pairing.key").is_file()
            || !Path::new(DIRECTORY)
                .join("Mac Mirror.app/Contents/MacOS/mac-mirror")
                .is_file());
    Ok(StartupState {
        supported: true,
        enabled,
        login: LoginState {
            at_login: login == 1,
            approval_required: login == 2 || (enabled && unsafe { mm_agent_requires_approval() }),
            update_required,
            code,
        },
    })
}

fn set_login_item(enabled: bool) -> Result<(), String> {
    let mut buffer = [0; 512];
    if unsafe { mm_startup_set(enabled, buffer.as_mut_ptr(), buffer.len()) } {
        return Ok(());
    }
    let message = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    Err(format!(
        "Could not change the Mac Mirror login item. {message}"
    ))
}

fn install(enabled: bool, port: u16) -> Result<Option<String>, String> {
    let output = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            AUTHORIZE,
            INSTALLER,
            if enabled { "enable" } else { "disable" },
        ])
        .arg(port.to_string())
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        if detail.contains("(-128)") {
            return Err("Administrator approval cancelled.".into());
        }
        return Err(format!(
            "Could not change login screen access. {}",
            detail.trim()
        ));
    }
    let code = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if code.is_empty() {
        return Ok(None);
    }
    crate::engine::boot::channel::pairing_key(&code)?;
    Ok(Some(code))
}

pub(super) fn configure(app: &AppHandle, enabled: bool) -> Result<StartupState, String> {
    let _guard = CHANGING
        .try_lock()
        .map_err(|_| "Startup settings are busy.")?;
    let port = listen_port(app)?;
    let login = unsafe { mm_startup_status() };
    if enabled {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        if exe != Path::new("/Applications/Mac Mirror.app/Contents/MacOS/mac-mirror") {
            return Err("Move the signed Mac Mirror release to Applications and reopen it.".into());
        }
        if !crate::permissions::state().input_control {
            return Err(
                "Allow Accessibility in System access before enabling login screen input.".into(),
            );
        }
        let register = !matches!(login, 1 | 2);
        if register {
            set_login_item(true)?;
        }
        let code = match install(true, port) {
            Ok(code) => code,
            Err(error) => {
                if register && let Err(rollback) = set_login_item(false) {
                    return Err(format!("{error} {rollback}"));
                }
                return Err(error);
            }
        };
        state(app, code)
    } else {
        if Path::new(PLIST).exists() || Path::new(DIRECTORY).exists() {
            install(false, port)?;
        }
        if matches!(login, 1 | 2) {
            set_login_item(false)?;
        }
        state(app, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_installer_without_changing_system_settings() {
        let directory = tempfile::tempdir().unwrap();
        let compiled = Command::new("/usr/bin/osacompile")
            .arg("-o")
            .arg(directory.path().join("startup.scpt"))
            .args(["-e", AUTHORIZE])
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        assert!(
            Command::new("/bin/sh")
                .args(["-n", "-c", INSTALLER])
                .status()
                .unwrap()
                .success()
        );
        let (prefix, _) = AUTHORIZE.split_once("return do shell script").unwrap();
        let script = format!("{prefix}return do shell script cmd\nend run");
        assert!(!script.contains("administrator privileges"));
        let arguments = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                &script,
                "printf '%s %s' \"$1\" \"$2\"",
                "enable",
                "4242",
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&arguments.stdout).trim(),
            "enable 4242"
        );
    }
}
