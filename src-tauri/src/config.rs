use crate::model::AppSettings;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;

pub const CONFIG_DIRECTORY_NAME: &str = "mac-mirror";
pub const CONFIG_FILE_NAME: &str = "config.json";

pub struct ConfigStore {
    path: PathBuf,
    recovery: Option<Recovery>,
}

struct Recovery {
    original: Vec<u8>,
    backup: PathBuf,
}

impl ConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            recovery: None,
        }
    }

    pub fn at_default_location() -> Result<Self, ConfigError> {
        Ok(Self::new(default_config_path()?))
    }

    #[cfg(test)]
    pub fn load(&self) -> Result<AppSettings, ConfigError> {
        Ok(serde_json::from_slice(&fs::read(&self.path)?)?)
    }

    pub fn load_or_create(&mut self) -> Result<AppSettings, ConfigError> {
        let contents = match fs::read(&self.path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let settings = AppSettings::default();
                save_to(&self.path, &settings)?;
                return Ok(settings);
            }
            Err(error) => return Err(error.into()),
        };
        match serde_json::from_slice(&contents) {
            Ok(settings) => {
                self.recovery = None;
                Ok(settings)
            }
            Err(_) => {
                self.recovery = Some(Recovery {
                    original: contents,
                    backup: self
                        .path
                        .with_file_name(format!("config.invalid-{}.json", uuid::Uuid::new_v4())),
                });
                Ok(AppSettings {
                    clipboard_enabled: false,
                    ..AppSettings::default()
                })
            }
        }
    }

    pub fn recovery_notice(&self) -> Option<String> {
        self.recovery.as_ref().map(|recovery| format!(
            "Could not read {}. Clipboard sharing is off and the device list is empty. Repair the file and restart, or save changes to back up the original to {} and use new settings.",
            self.path.display(), recovery.backup.display()
        ))
    }

    pub fn save(&mut self, settings: &AppSettings) -> Result<(), ConfigError> {
        if let Some(recovery) = &self.recovery {
            if fs::read(&self.path)? != recovery.original {
                return Err(ConfigError::Changed);
            }
            write_atomic(&recovery.backup, &recovery.original)?;
        }
        save_to(&self.path, settings)?;
        self.recovery = None;
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("the operating system did not provide a configuration directory")]
    ConfigDirectoryUnavailable,
    #[error("configuration I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid configuration JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("configuration changed during recovery, restart Mac Mirror to reload it")]
    Changed,
}

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    let directory = dirs::config_dir().ok_or(ConfigError::ConfigDirectoryUnavailable)?;
    Ok(directory.join(CONFIG_DIRECTORY_NAME).join(CONFIG_FILE_NAME))
}

pub fn save_to(path: impl AsRef<Path>, settings: &AppSettings) -> Result<(), ConfigError> {
    let mut contents = serde_json::to_vec_pretty(settings)?;
    contents.push(b'\n');
    write_atomic(path.as_ref(), &contents)?;
    Ok(())
}

pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_file_name(format!(".mac-mirror-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    let result = file.write_all(contents).and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_replacement_preserves_the_destination_and_removes_the_temporary_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE_NAME);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("original"), b"keep").unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        assert_eq!(fs::read(path.join("original")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[test]
    fn optional_keyboard_features_default_off_for_new_and_existing_settings() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE_NAME);
        let mut store = ConfigStore::new(&path);
        let settings = store.load_or_create().unwrap();
        assert!(!settings.mirror_media_keys);
        assert!(!settings.windows_text_shortcuts);
        assert!(!settings.swap_command_control);
        assert!(!settings.bluetooth_keyboard);
        assert!(!settings.windows_russian_layout);
        let mut legacy = serde_json::to_value(&settings).unwrap();
        let fields = legacy.as_object_mut().unwrap();
        fields.remove("mirrorMediaKeys");
        fields.remove("windowsTextShortcuts");
        fields.remove("swapCommandControl");
        fields.remove("windowsRussianLayout");
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut migrated = store.load().unwrap();
        assert_eq!(migrated, settings);
        for (media, text, russian) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
            (true, true, true),
            (false, false, false),
        ] {
            migrated.mirror_media_keys = media;
            migrated.windows_text_shortcuts = text;
            migrated.swap_command_control = russian;
            migrated.bluetooth_keyboard = russian;
            migrated.windows_russian_layout = russian;
            store.save(&migrated).unwrap();
            assert_eq!(store.load().unwrap(), migrated);
        }
    }

    #[test]
    fn linear_mouse_movement_defaults_on_and_preserves_an_explicit_opt_out() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE_NAME);
        let mut store = ConfigStore::new(&path);
        let settings = store.load_or_create().unwrap();
        assert!(settings.linear_mouse_movement);
        assert!(store.load().unwrap().linear_mouse_movement);

        let mut legacy = serde_json::to_value(&settings).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("linearMouseMovement");
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let mut migrated = store.load().unwrap();
        assert!(migrated.linear_mouse_movement);
        assert_eq!(migrated.device_id, settings.device_id);

        migrated.linear_mouse_movement = false;
        store.save(&migrated).unwrap();
        assert!(!store.load().unwrap().linear_mouse_movement);
    }

    #[test]
    fn invalid_config_is_preserved_until_a_successful_save() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE_NAME);
        let broken = br#"{"deviceName":"unfinished"#;
        fs::write(&path, broken).unwrap();
        let mut store = ConfigStore::new(&path);
        let settings = store.load_or_create().unwrap();
        assert!(store.recovery_notice().is_some());
        assert!(!settings.clipboard_enabled);
        assert!(settings.peers.is_empty() && settings.approved_device_ids.is_empty());
        assert_eq!(fs::read(&path).unwrap(), broken);
        let backup = store.recovery.as_ref().unwrap().backup.clone();
        assert!(!backup.exists());
        store.save(&settings).unwrap();
        assert_eq!(fs::read(backup).unwrap(), broken);
        assert_eq!(store.load().unwrap(), settings);
        assert!(store.recovery_notice().is_none());
    }

    #[test]
    fn recovery_never_replaces_a_manually_repaired_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE_NAME);
        fs::write(&path, b"").unwrap();
        let mut store = ConfigStore::new(&path);
        let temporary = store.load_or_create().unwrap();
        let repaired = AppSettings::default();
        save_to(&path, &repaired).unwrap();
        assert!(matches!(store.save(&temporary), Err(ConfigError::Changed)));
        assert_eq!(store.load().unwrap(), repaired);
    }
}
