#[cfg(target_os = "macos")]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    pub id: String,
    pub name: String,
    pub current_input: Option<u16>,
    pub supported: bool,
}

#[derive(Debug, Error)]
pub enum MonitorError {
    #[cfg(not(any(windows, target_os = "macos")))]
    #[error("monitor input switching is not supported on this platform")]
    Unsupported,
    #[error("monitor not found: {0}")]
    NotFound(String),
    #[error("monitor operation failed: {0}")]
    Platform(String),
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>, MonitorError> {
    platform::list_monitors()
}

pub fn get_input(monitor_id: &str) -> Result<u16, MonitorError> {
    platform::get_input(monitor_id)
}

pub fn set_input(monitor_id: &str, input: u16) -> Result<(), MonitorError> {
    platform::set_input(monitor_id, input)
}

pub fn toggle_input(monitor_id: &str, first: u16, second: u16) -> Result<u16, MonitorError> {
    platform::toggle_input(monitor_id, first, second)
}

#[cfg(target_os = "macos")]
pub fn configure_m1ddc_path(path: impl Into<PathBuf>) {
    platform::configure_m1ddc_path(Some(path.into()));
}

#[cfg(windows)]
mod platform {
    use windows::Win32::Devices::Display::{
        DestroyPhysicalMonitor, GetNumberOfPhysicalMonitorsFromHMONITOR,
        GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, PHYSICAL_MONITOR,
        SetVCPFeature,
    };
    use windows::Win32::Foundation::{HANDLE, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows::core::BOOL;

    use super::{MonitorError, MonitorInfo};

    const INPUT_SOURCE_VCP_CODE: u8 = 0x60;

    struct PhysicalTarget {
        id: String,
        name: String,
        handle: HANDLE,
    }

    impl Drop for PhysicalTarget {
        fn drop(&mut self) {
            let _ = unsafe { DestroyPhysicalMonitor(self.handle) };
        }
    }

    pub fn list_monitors() -> Result<Vec<MonitorInfo>, MonitorError> {
        Ok(enumerate_targets()?
            .iter()
            .map(|target| {
                let current_input = read_input(target.handle).ok();
                MonitorInfo {
                    id: target.id.clone(),
                    name: target.name.clone(),
                    supported: current_input.is_some(),
                    current_input,
                }
            })
            .collect())
    }

    pub fn get_input(monitor_id: &str) -> Result<u16, MonitorError> {
        let targets = enumerate_targets()?;
        let target = find_target(&targets, monitor_id)?;
        read_input(target.handle)
    }

    pub fn set_input(monitor_id: &str, input: u16) -> Result<(), MonitorError> {
        let targets = enumerate_targets()?;
        let target = find_target(&targets, monitor_id)?;
        write_input(target.handle, input)
    }

    pub fn toggle_input(monitor_id: &str, first: u16, second: u16) -> Result<u16, MonitorError> {
        let targets = enumerate_targets()?;
        let target = find_target(&targets, monitor_id)?;
        let current = read_input(target.handle)?;
        let next = if current == first { second } else { first };
        write_input(target.handle, next)?;
        Ok(next)
    }

    fn find_target<'a>(
        targets: &'a [PhysicalTarget],
        monitor_id: &str,
    ) -> Result<&'a PhysicalTarget, MonitorError> {
        targets
            .iter()
            .find(|target| target.id == monitor_id)
            .ok_or_else(|| MonitorError::NotFound(monitor_id.to_owned()))
    }

    fn read_input(handle: HANDLE) -> Result<u16, MonitorError> {
        let mut current = 0;
        let success = unsafe {
            GetVCPFeatureAndVCPFeatureReply(handle, INPUT_SOURCE_VCP_CODE, None, &mut current, None)
        };
        if success == 0 {
            return Err(MonitorError::Platform(
                "DDC/CI input query failed".to_owned(),
            ));
        }
        u16::try_from(current)
            .map_err(|_| MonitorError::Platform(format!("invalid DDC input value: {current}")))
    }

    fn write_input(handle: HANDLE, input: u16) -> Result<(), MonitorError> {
        let success = unsafe { SetVCPFeature(handle, INPUT_SOURCE_VCP_CODE, u32::from(input)) };
        if success == 0 {
            Err(MonitorError::Platform(format!(
                "DDC/CI rejected input value {input}"
            )))
        } else {
            Ok(())
        }
    }

    fn enumerate_targets() -> Result<Vec<PhysicalTarget>, MonitorError> {
        let mut logical_monitors = Vec::new();
        let result = unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(collect_logical_monitor),
                LPARAM((&mut logical_monitors as *mut Vec<HMONITOR>) as isize),
            )
        };
        if !result.as_bool() {
            return Err(MonitorError::Platform(
                "failed to enumerate Windows displays".to_owned(),
            ));
        }

        let mut targets = Vec::new();
        for (logical_index, logical_monitor) in logical_monitors.into_iter().enumerate() {
            let mut count = 0;
            unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(logical_monitor, &mut count) }
                .map_err(|error| MonitorError::Platform(error.to_string()))?;
            if count == 0 {
                continue;
            }
            let mut physical_monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
            unsafe { GetPhysicalMonitorsFromHMONITOR(logical_monitor, &mut physical_monitors) }
                .map_err(|error| MonitorError::Platform(error.to_string()))?;

            for (physical_index, physical_monitor) in physical_monitors.into_iter().enumerate() {
                let description = physical_monitor.szPhysicalMonitorDescription;
                let description_len = description
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(description.len());
                let name = String::from_utf16_lossy(&description[..description_len]);
                targets.push(PhysicalTarget {
                    id: format!("win:{logical_index}:{physical_index}"),
                    name: if name.is_empty() {
                        format!("Display {}", targets.len() + 1)
                    } else {
                        name
                    },
                    handle: physical_monitor.hPhysicalMonitor,
                });
            }
        }
        Ok(targets)
    }

    unsafe extern "system" fn collect_logical_monitor(
        monitor: HMONITOR,
        _device_context: HDC,
        _bounds: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let monitors = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        monitors.push(monitor);
        BOOL(1)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::env;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::sync::{OnceLock, RwLock};

    use super::{MonitorError, MonitorInfo};

    static M1DDC_PATH: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();

    pub fn list_monitors() -> Result<Vec<MonitorInfo>, MonitorError> {
        let path = resolve_m1ddc()?;
        let output = run(&path, &["display", "list"])?;
        Ok(output
            .lines()
            .filter_map(parse_display_line)
            .map(|(id, name)| {
                let current_input = get_input_with_path(&path, &id).ok();
                MonitorInfo {
                    id,
                    name,
                    supported: current_input.is_some(),
                    current_input,
                }
            })
            .collect())
    }

    pub fn get_input(monitor_id: &str) -> Result<u16, MonitorError> {
        get_input_with_path(&resolve_m1ddc()?, monitor_id)
    }

    pub fn set_input(monitor_id: &str, input: u16) -> Result<(), MonitorError> {
        set_input_with_path(&resolve_m1ddc()?, monitor_id, input)
    }

    pub fn toggle_input(monitor_id: &str, first: u16, second: u16) -> Result<u16, MonitorError> {
        let path = resolve_m1ddc()?;
        let current = get_input_with_path(&path, monitor_id)?;
        let next = if current == first { second } else { first };
        set_input_with_path(&path, monitor_id, next)?;
        Ok(next)
    }

    pub fn configure_m1ddc_path(path: Option<PathBuf>) {
        if let Ok(mut configured) = configured_path().write() {
            *configured = path;
        }
    }

    fn configured_path() -> &'static RwLock<Option<PathBuf>> {
        M1DDC_PATH.get_or_init(|| RwLock::new(None))
    }

    fn get_input_with_path(path: &Path, monitor_id: &str) -> Result<u16, MonitorError> {
        let output = run(path, &["display", monitor_id, "get", "input"])?;
        parse_input(&output).ok_or_else(|| {
            MonitorError::Platform(format!(
                "m1ddc returned an invalid input value for {monitor_id}: {output}"
            ))
        })
    }

    fn set_input_with_path(path: &Path, monitor_id: &str, input: u16) -> Result<(), MonitorError> {
        let input = input.to_string();
        run(path, &["display", monitor_id, "set", "input", &input]).map(|_| ())
    }

    fn run(path: &Path, arguments: &[&str]) -> Result<String, MonitorError> {
        let output = Command::new(path)
            .args(arguments)
            .output()
            .map_err(|error| MonitorError::Platform(error.to_string()))?;
        checked_stdout(output)
    }

    fn checked_stdout(output: Output) -> Result<String, MonitorError> {
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            Err(MonitorError::Platform(if stderr.is_empty() {
                format!("m1ddc exited with {}", output.status)
            } else {
                stderr
            }))
        }
    }

    fn resolve_m1ddc() -> Result<PathBuf, MonitorError> {
        if let Ok(configured) = configured_path().read() {
            if let Some(path) = configured.as_ref() {
                return existing_path(path).ok_or_else(|| {
                    MonitorError::Platform(format!(
                        "configured m1ddc executable does not exist: {}",
                        path.display()
                    ))
                });
            }
        }

        let mut candidates = Vec::new();
        if let Some(path) = env::var_os("M1DDC_PATH") {
            candidates.push(PathBuf::from(path));
        }
        if let Ok(executable) = env::current_exe() {
            if let Some(directory) = executable.parent() {
                candidates.push(directory.join("m1ddc"));
                candidates.push(directory.join("../Resources/m1ddc"));
            }
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/m1ddc"));
        candidates.push(PathBuf::from("/usr/local/bin/m1ddc"));
        if let Some(path) = env::var_os("PATH") {
            candidates.extend(env::split_paths(&path).map(|directory| directory.join("m1ddc")));
        }

        candidates
            .into_iter()
            .find_map(|path| existing_path(&path))
            .ok_or_else(|| {
                MonitorError::Platform(
                    "m1ddc executable was not found; configure its bundled resource path"
                        .to_owned(),
                )
            })
    }

    fn existing_path(path: &Path) -> Option<PathBuf> {
        path.is_file().then(|| path.to_path_buf())
    }

    fn parse_display_line(line: &str) -> Option<(String, String)> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }

        let (ordinal, body) = if let Some(rest) = line.strip_prefix('[') {
            let closing = rest.find(']')?;
            (&rest[..closing], rest[closing + 1..].trim())
        } else {
            let boundary = line
                .find(|character: char| character.is_whitespace())
                .unwrap_or(line.len());
            (&line[..boundary], line[boundary..].trim())
        };
        if ordinal.parse::<usize>().is_err() {
            return None;
        }

        let body = body.trim_start_matches('-').trim();
        let (id, name) = if let Some(closing) = body.rfind(')') {
            if let Some(opening) = body[..closing].rfind('(') {
                let id = body[opening + 1..closing].trim();
                let name = body[..opening].trim();
                (
                    if id.is_empty() { ordinal } else { id },
                    if name.is_empty() {
                        "External display"
                    } else {
                        name
                    },
                )
            } else {
                (ordinal, body)
            }
        } else {
            (ordinal, body)
        };
        Some((
            id.to_owned(),
            if name.is_empty() {
                format!("Display {ordinal}")
            } else {
                name.to_owned()
            },
        ))
    }

    fn parse_input(output: &str) -> Option<u16> {
        output
            .split(|character: char| {
                character.is_whitespace()
                    || matches!(character, ':' | '=' | '(' | ')' | '[' | ']' | ',')
            })
            .filter(|token| !token.is_empty())
            .filter_map(|token| {
                token
                    .strip_prefix("0x")
                    .or_else(|| token.strip_prefix("0X"))
                    .map(|hex| u16::from_str_radix(hex, 16).ok())
                    .unwrap_or_else(|| token.parse::<u16>().ok())
            })
            .next_back()
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::{MonitorError, MonitorInfo};

    pub fn list_monitors() -> Result<Vec<MonitorInfo>, MonitorError> {
        Ok(Vec::new())
    }

    pub fn get_input(_monitor_id: &str) -> Result<u16, MonitorError> {
        Err(MonitorError::Unsupported)
    }

    pub fn set_input(_monitor_id: &str, _input: u16) -> Result<(), MonitorError> {
        Err(MonitorError::Unsupported)
    }

    pub fn toggle_input(_monitor_id: &str, _first: u16, _second: u16) -> Result<u16, MonitorError> {
        Err(MonitorError::Unsupported)
    }
}
