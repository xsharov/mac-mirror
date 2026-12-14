#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct State {
    enabled: bool,
    managed: bool,
}

#[tauri::command]
pub(crate) async fn get_universal_control_state() -> Result<State, String> {
    access(None).await
}

#[tauri::command]
pub(crate) async fn set_universal_control_enabled(enabled: bool) -> Result<State, String> {
    access(Some(enabled)).await
}

#[cfg(not(target_os = "macos"))]
async fn access(_: Option<bool>) -> Result<State, String> {
    Err("Universal Control is available only on macOS.".into())
}

#[cfg(target_os = "macos")]
async fn access(enabled: Option<bool>) -> Result<State, String> {
    tauri::async_runtime::spawn_blocking(move || {
        macos::preference("com.apple.universalcontrol", enabled)
    })
    .await
    .map_err(|_| "Could not access Universal Control settings.".to_owned())?
}

#[cfg(target_os = "macos")]
mod macos {
    use super::State;
    use objc2_core_foundation::{
        CFBoolean, CFPreferencesAppSynchronize, CFPreferencesAppValueIsForced,
        CFPreferencesCopyAppValue, CFPreferencesGetAppBooleanValue, CFPreferencesSetValue,
        CFPreferencesSynchronize, CFString, kCFPreferencesCurrentHost, kCFPreferencesCurrentUser,
    };

    fn read(domain: &CFString, key: &CFString) -> Result<State, String> {
        if !CFPreferencesAppSynchronize(domain) {
            return Err("Could not read the macOS Universal Control setting.".into());
        }
        let mut valid = 0;
        let disabled = unsafe { CFPreferencesGetAppBooleanValue(key, domain, &mut valid) };
        if valid == 0 && CFPreferencesCopyAppValue(key, domain).is_some() {
            return Err(
                "Unexpected Universal Control setting. Check Displays in System Settings.".into(),
            );
        }
        Ok(State {
            enabled: !disabled,
            managed: CFPreferencesAppValueIsForced(key, domain),
        })
    }

    fn write(domain: &CFString, key: &CFString, disabled: Option<bool>) -> Result<(), String> {
        let user = unsafe { kCFPreferencesCurrentUser };
        let host = unsafe { kCFPreferencesCurrentHost };
        let value = disabled.map(CFBoolean::new);
        unsafe {
            CFPreferencesSetValue(key, value.map(AsRef::as_ref), domain, user, host);
        }
        if !CFPreferencesSynchronize(domain, user, host) {
            return Err("Could not save the Universal Control setting on this Mac.".into());
        }
        Ok(())
    }

    pub(super) fn preference(name: &str, requested: Option<bool>) -> Result<State, String> {
        let domain = CFString::from_str(name);
        let key = CFString::from_str("Disable");
        let state = read(&domain, &key)?;
        let Some(enabled) = requested else {
            return Ok(state);
        };
        if state.managed {
            return Err("Universal Control is managed by your organization.".into());
        }
        if enabled == state.enabled {
            return Ok(state);
        }
        write(&domain, &key, Some(!enabled))?;
        let updated = read(&domain, &key)?;
        if updated.enabled != enabled {
            return Err(
                "macOS did not apply the change. Check Displays in System Settings.".into(),
            );
        }
        Ok(updated)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use objc2_core_foundation::CFPreferencesCopyValue;

        #[test]
        fn private_domain_defaults_to_on_without_writing_and_tracks_host_changes() {
            let name = format!("local.macmirror.uc-test.{}", uuid::Uuid::new_v4());
            let domain = CFString::from_str(&name);
            let key = CFString::from_str("Disable");
            let local = || unsafe {
                CFPreferencesCopyValue(
                    &key,
                    &domain,
                    kCFPreferencesCurrentUser,
                    kCFPreferencesCurrentHost,
                )
            };
            assert!(preference(&name, None).unwrap().enabled);
            assert!(local().is_none());
            assert!(preference(&name, Some(true)).unwrap().enabled);
            assert!(local().is_none());
            for enabled in [false, true, false] {
                let state = preference(&name, Some(enabled)).unwrap();
                assert_eq!(
                    state,
                    State {
                        enabled,
                        managed: false
                    }
                );
                assert_eq!(preference(&name, None).unwrap(), state);
                assert_eq!(
                    local()
                        .unwrap()
                        .downcast_ref::<CFBoolean>()
                        .unwrap()
                        .as_bool(),
                    !enabled
                );
            }
            write(&domain, &key, None).unwrap();
            assert!(local().is_none());
            assert!(preference(&name, None).unwrap().enabled);
        }
    }
}

#[cfg(all(test, not(target_os = "macos")))]
#[tokio::test]
async fn system_preference_is_not_available_outside_macos() {
    assert!(get_universal_control_state().await.is_err());
    assert!(set_universal_control_enabled(false).await.is_err());
}
