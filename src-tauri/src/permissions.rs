#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Permission {
    Accessibility,
    InputMonitoring,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionState {
    pub macos: bool,
    pub accessibility: bool,
    pub input_monitoring: bool,
    pub input_control: bool,
}

#[cfg(not(target_os = "macos"))]
pub fn state() -> PermissionState {
    PermissionState {
        macos: false,
        accessibility: true,
        input_monitoring: true,
        input_control: true,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn request(_: Permission) -> PermissionState {
    state()
}

#[tauri::command]
pub fn open_permission_settings(permission: Permission) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Err("System access settings are only available on macOS.".into());
    }
    let pane = match permission {
        Permission::Accessibility => "Privacy_Accessibility",
        Permission::InputMonitoring => "Privacy_ListenEvent",
    };
    let status = std::process::Command::new("/usr/bin/open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{pane}"
        ))
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() {
        return Err("Could not open System Settings.".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_uchar, c_void};

    use super::{Permission, PermissionState};

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> c_uchar;
        fn AXIsProcessTrustedWithOptions(options: *const c_void) -> c_uchar;
        static kAXTrustedCheckOptionPrompt: *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorDefault: *const c_void;
        static kCFTypeDictionaryKeyCallBacks: *const c_void;
        static kCFTypeDictionaryValueCallBacks: *const c_void;
        static kCFBooleanTrue: *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            count: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFRelease(value: *const c_void);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightListenEventAccess() -> c_uchar;
        fn CGPreflightPostEventAccess() -> c_uchar;
        fn CGRequestListenEventAccess() -> c_uchar;
        fn CGRequestPostEventAccess() -> c_uchar;
    }

    pub fn state() -> PermissionState {
        PermissionState {
            macos: true,
            accessibility: unsafe { AXIsProcessTrusted() != 0 },
            input_monitoring: unsafe { CGPreflightListenEventAccess() != 0 },
            input_control: unsafe { CGPreflightPostEventAccess() != 0 },
        }
    }

    pub fn request(permission: Permission) -> PermissionState {
        let current = state();
        unsafe {
            if matches!(permission, Permission::InputMonitoring) {
                if !current.input_monitoring {
                    CGRequestListenEventAccess();
                }
            } else if !current.accessibility {
                let key = kAXTrustedCheckOptionPrompt;
                let value = kCFBooleanTrue;
                let options = CFDictionaryCreate(
                    kCFAllocatorDefault,
                    &key,
                    &value,
                    1,
                    kCFTypeDictionaryKeyCallBacks,
                    kCFTypeDictionaryValueCallBacks,
                );
                if !options.is_null() {
                    AXIsProcessTrustedWithOptions(options);
                    CFRelease(options);
                }
            } else if !current.input_control {
                CGRequestPostEventAccess();
            }
        }
        state()
    }
}

#[cfg(target_os = "macos")]
pub use macos::{request, state};
