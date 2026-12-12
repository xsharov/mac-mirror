use crate::model::AppSettings;
use std::{
    fs::{self, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;

pub const CONFIG_DIRECTORY_NAME: &str = "mac-mirror";
pub const CONFIG_FILE_NAME: &str = "config.json";

#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn at_default_location() -> Result<Self, ConfigError> {
        Ok(Self::new(default_config_path()?))
    }

    pub fn load(&self) -> Result<AppSettings, ConfigError> {
        load_from(&self.path)
    }

    pub fn load_or_create(&self) -> Result<AppSettings, ConfigError> {
        match self.load() {
            Ok(settings) => Ok(settings),
            Err(ConfigError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                let settings = AppSettings::default();
                self.save(&settings)?;
                Ok(settings)
            }
            Err(error) => Err(error),
        }
    }

    pub fn save(&self, settings: &AppSettings) -> Result<(), ConfigError> {
        save_to(&self.path, settings)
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
}

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    let directory = dirs::config_dir().ok_or(ConfigError::ConfigDirectoryUnavailable)?;
    Ok(directory.join(CONFIG_DIRECTORY_NAME).join(CONFIG_FILE_NAME))
}

pub fn load_from(path: impl AsRef<Path>) -> Result<AppSettings, ConfigError> {
    let file = File::open(path)?;
    Ok(serde_json::from_reader(BufReader::new(file))?)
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
    fn linear_mouse_movement_defaults_on_and_preserves_an_explicit_opt_out() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CONFIG_FILE_NAME);
        let store = ConfigStore::new(&path);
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
}
