#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(all(windows, not(test)))]
mod windows;
#[cfg(all(windows, test))]
mod windows {
    use crate::{engine::boot::channel::Key, model::DeviceId};
    use std::{cell::RefCell, collections::HashMap};

    thread_local! {
        static KEYS: RefCell<HashMap<DeviceId, Key>> = RefCell::default();
    }

    pub(crate) fn login_key(id: DeviceId) -> Result<Option<Key>, String> {
        Ok(KEYS.with_borrow(|keys| keys.get(&id).copied()))
    }

    pub(crate) fn save_login_key(id: DeviceId, key: Option<Key>) -> Result<(), String> {
        KEYS.with_borrow_mut(|keys| match key {
            Some(key) => keys.insert(id, key),
            None => keys.remove(&id),
        });
        Ok(())
    }
}
#[cfg(windows)]
pub(crate) use windows::{login_key, save_login_key};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupState {
    supported: bool,
    enabled: bool,
    #[cfg(target_os = "macos")]
    login: macos::LoginState,
}

#[tauri::command]
pub fn get_startup_state(app: tauri::AppHandle) -> Result<StartupState, String> {
    #[cfg(windows)]
    {
        use tauri_plugin_autostart::ManagerExt;

        let enabled = app
            .autolaunch()
            .is_enabled()
            .map_err(|error| format!("could not read Windows startup setting: {error}"))?;
        Ok(StartupState {
            supported: true,
            enabled,
        })
    }
    #[cfg(target_os = "macos")]
    {
        macos::state(&app, None)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = app;
        Ok(StartupState {
            supported: false,
            enabled: false,
        })
    }
}

#[tauri::command]
pub async fn set_startup_enabled(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<StartupState, String> {
    #[cfg(windows)]
    {
        use tauri_plugin_autostart::ManagerExt;

        let manager = app.autolaunch();
        if enabled {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|error| format!("could not change Windows startup setting: {error}"))?;
        Ok(StartupState {
            supported: true,
            enabled,
        })
    }
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(move || macos::configure(&app, enabled))
            .await
            .map_err(|error| error.to_string())?
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, enabled);
        Err("Startup is unavailable on this platform.".into())
    }
}

#[tauri::command]
pub fn copy_login_code(code: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        crate::pasteboard::copy_login_code(&code)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = code;
        Err("Pairing codes are generated on the Mac.".into())
    }
}

#[tauri::command]
pub fn open_startup_settings() {
    #[cfg(target_os = "macos")]
    macos::open_settings();
}

#[tauri::command]
pub fn has_login_pairing(id: crate::model::DeviceId) -> Result<bool, String> {
    #[cfg(windows)]
    return login_key(id).map(|key| key.is_some());
    #[cfg(not(windows))]
    {
        let _ = id;
        Ok(false)
    }
}

#[tauri::command]
pub(crate) fn set_login_pairing(
    id: crate::model::DeviceId,
    code: Option<String>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let key = code
            .as_deref()
            .map(crate::engine::boot::channel::pairing_key)
            .transpose()?;
        state
            .engine
            .request(|reply| crate::engine::EngineCommand::SetLoginKey(id, key, reply))?
    }
    #[cfg(not(windows))]
    {
        let _ = (id, code, state);
        Err("Pairing a Mac login screen requires Windows.".into())
    }
}

pub(crate) fn minimized() -> bool {
    #[cfg(target_os = "macos")]
    if macos::launched_at_login() {
        return true;
    }
    std::env::args_os().any(|arg| arg == "--minimized")
}
