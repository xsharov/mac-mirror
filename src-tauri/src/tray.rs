use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

const OPEN: &str = "tray-open";
const TOGGLE_AUDIO: &str = "tray-toggle-audio";
const QUIT: &str = "tray-quit";

struct TrayState {
    _icon: TrayIcon<Wry>,
}

pub fn install(app: &mut tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, OPEN, "Open Mac Mirror", true, None::<&str>)?;
    let toggle = MenuItem::with_id(app, TOGGLE_AUDIO, "Start / Stop Audio", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, QUIT, "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &toggle, &quit])?;
    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or_else(|| std::io::Error::other("Mac Mirror icon is unavailable"))?;
    let tray = TrayIconBuilder::with_id("main-tray")
        .icon(icon)
        .tooltip("Mac Mirror")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            OPEN => show_main_window(app),
            TOGGLE_AUDIO => toggle_audio(app),
            QUIT => {
                stop_audio(app);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)?;
    app.manage(TrayState { _icon: tray });
    Ok(())
}

pub fn show_main_window(app: &AppHandle<Wry>) {
    #[cfg(target_os = "macos")]
    let _ = app.show();
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub fn stop_audio(app: &AppHandle<Wry>) {
    #[cfg(target_os = "macos")]
    let _ = app.state::<crate::audio::SenderService>().stop();
    #[cfg(windows)]
    let _ = app.state::<crate::audio::ReceiverService>().stop();
}

fn toggle_audio(app: &AppHandle<Wry>) {
    #[cfg(target_os = "macos")]
    let result = app.state::<crate::audio::SenderService>().toggle();
    #[cfg(windows)]
    let result = app.state::<crate::audio::ReceiverService>().toggle();
    #[cfg(not(any(target_os = "macos", windows)))]
    let result: Result<bool, String> = Err("audio is unsupported on this platform".to_owned());
    if result.is_err() {
        show_main_window(app);
    }
}
