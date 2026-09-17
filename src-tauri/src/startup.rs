#[derive(serde::Serialize)]
pub struct StartupState {
    supported: bool,
    enabled: bool,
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
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(StartupState {
            supported: false,
            enabled: false,
        })
    }
}

#[tauri::command]
pub fn set_startup_enabled(app: tauri::AppHandle, enabled: bool) -> Result<StartupState, String> {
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
    #[cfg(not(windows))]
    {
        let _ = (app, enabled);
        Err("login startup is available on Windows".to_owned())
    }
}
