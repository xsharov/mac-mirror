use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateStatus {
    current: &'static str,
    available: Option<String>,
}

#[tauri::command]
pub(crate) async fn check_app_update(app: tauri::AppHandle) -> Result<UpdateStatus, String> {
    #[cfg(any(windows, target_os = "macos"))]
    let available = desktop::check(&app).await?.map(|update| update.version);
    #[cfg(not(any(windows, target_os = "macos")))]
    let available = {
        let _ = app;
        None
    };
    Ok(UpdateStatus {
        current: env!("CARGO_PKG_VERSION"),
        available,
    })
}

#[tauri::command]
pub(crate) async fn install_app_update(
    app: tauri::AppHandle,
    version: String,
) -> Result<(), String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        desktop::install(app, version).await
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, version);
        Err("Updates are available on Windows and macOS.".into())
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod desktop {
    use std::time::Duration;

    use tauri::{AppHandle, Manager};
    use tauri_plugin_updater::{Update, UpdaterExt};

    use crate::{
        AppState,
        engine::{EngineCommand, FileTransferStatus},
    };

    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    pub(super) async fn check(app: &AppHandle) -> Result<Option<Update>, String> {
        let builder = app.updater_builder().timeout(Duration::from_secs(120));
        #[cfg(windows)]
        let builder = {
            let handle = app.clone();
            builder.on_before_exit(move || {
                crate::shutdown_application(&handle);
                handle.cleanup_before_exit();
            })
        };
        let updater = builder.build().map_err(|error| error.to_string())?;
        let update = tokio::time::timeout(Duration::from_secs(15), updater.check())
            .await
            .map_err(|_| "GitHub did not respond. Try again later.")?
            .map_err(|error| format!("Could not check for updates. {error}"))?;
        if let Some(update) = &update
            && !update
                .download_url
                .as_str()
                .starts_with("https://github.com/xsharov/mac-mirror/releases/download/")
        {
            return Err("Unexpected update location.".into());
        }
        Ok(update)
    }

    fn busy(status: FileTransferStatus) -> bool {
        matches!(
            status,
            FileTransferStatus::Preparing
                | FileTransferStatus::Connecting
                | FileTransferStatus::Transferring
        )
    }

    pub(super) async fn install(app: AppHandle, version: String) -> Result<(), String> {
        let _lock = INSTALL
            .try_lock()
            .map_err(|_| "An update is already in progress.")?;
        let mut update = check(&app)
            .await?
            .filter(|candidate| candidate.version == version)
            .ok_or("The release changed. Check for updates again.")?;
        update.timeout = Some(Duration::from_secs(120));
        let bytes = update
            .download(|_, _| {}, || {})
            .await
            .map_err(|error| format!("Could not download or verify the update. {error}"))?;
        let engine = app.state::<AppState>().engine.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let snapshot = engine.request(EngineCommand::GetSnapshot)?;
            if snapshot
                .transfers
                .iter()
                .any(|transfer| busy(transfer.status))
            {
                return Err("Finish or cancel file transfers before updating.".to_owned());
            }
            engine.request(EngineCommand::Release)?;
            update
                .install(bytes)
                .map_err(|error| format!("Could not install the update. {error}"))
        })
        .await
        .map_err(|error| error.to_string())??;
        app.request_restart();
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn only_unfinished_transfers_prevent_restart() {
        use FileTransferStatus::*;
        assert!([Preparing, Connecting, Transferring].into_iter().all(busy));
        assert!(![Completed, Failed, Cancelled].into_iter().any(busy));
    }
}
