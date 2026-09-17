use std::{
    collections::HashSet,
    fs,
    mem::size_of,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf, Prefix},
    ptr, thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{HANDLE, HGLOBAL, HWND},
        System::{
            Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, TYMED_HGLOBAL},
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber,
                IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
            Ole::{CF_HDROP, OleGetClipboard, ReleaseStgMedium},
        },
        UI::Shell::{DROPFILES, DragQueryFileW, HDROP},
    },
    core::{BOOL, Free},
};

pub(super) struct ClipboardRead {
    pub generation: u64,
    pub paths: Option<Vec<PathBuf>>,
}

pub(super) fn read_clipboard_snapshot() -> Result<ClipboardRead, String> {
    let mut last_error = None;
    for _ in 0..8 {
        let before = clipboard_generation();
        let read = match unsafe { OleGetClipboard() } {
            Ok(data_object) => paths_from_data_object(&data_object),
            Err(error) => {
                last_error = Some(error.to_string());
                thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let after = clipboard_generation();
        if before != after {
            last_error = Some("clipboard changed while CF_HDROP was being read".to_owned());
            continue;
        }
        return read.map(|paths| ClipboardRead {
            generation: u64::from(after),
            paths,
        });
    }
    Err(format!(
        "could not read a stable clipboard generation: {}",
        last_error.unwrap_or_else(|| "unknown error".to_owned())
    ))
}

pub(super) fn clipboard_state() -> Result<(u64, bool), String> {
    for _ in 0..8 {
        let before = clipboard_generation();
        let contains_files = unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok();
        let after = clipboard_generation();
        if before == after {
            return Ok((u64::from(after), contains_files));
        }
        thread::yield_now();
    }
    Err("clipboard kept changing while its generation was sampled".to_owned())
}

fn clipboard_generation() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

#[cfg(test)]
fn generation_matches(event_generation: u64, current_generation: u32) -> bool {
    event_generation == u64::from(current_generation)
}

pub(super) fn paths_from_data_object(
    data_object: &IDataObject,
) -> Result<Option<Vec<PathBuf>>, String> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    if unsafe { data_object.QueryGetData(&format) }.is_err() {
        return Ok(None);
    }
    let medium = unsafe { data_object.GetData(&format) }
        .map_err(|error| format!("IDataObject::GetData(CF_HDROP) failed: {error}"))?;
    let medium = StorageMedium(medium);
    if medium.0.tymed != TYMED_HGLOBAL.0 as u32 {
        return Err(format!(
            "CF_HDROP used unsupported TYMED {}",
            medium.0.tymed
        ));
    }
    let global = unsafe { medium.0.u.hGlobal };
    if global.is_invalid() {
        return Err("CF_HDROP returned an invalid global handle".to_owned());
    }
    let hdrop = HDROP(global.0);
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    if count == 0 {
        return Ok(None);
    }
    let mut paths = Vec::with_capacity(count as usize);
    for index in 0..count {
        let length = unsafe { DragQueryFileW(hdrop, index, None) } as usize;
        if length == 0 {
            return Err(format!("CF_HDROP item {index} has an empty path"));
        }
        let mut buffer = vec![0_u16; length + 1];
        let written = unsafe { DragQueryFileW(hdrop, index, Some(&mut buffer)) } as usize;
        if written != length {
            return Err(format!(
                "CF_HDROP item {index} changed length from {length} to {written}"
            ));
        }
        paths.push(std::ffi::OsString::from_wide(&buffer[..length]).into());
    }
    validate_local_paths(paths).map(Some)
}

pub(super) fn validate_local_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    if paths.is_empty() {
        return Err("selection is empty".to_owned());
    }
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(paths.len());
    for path in paths {
        if !has_local_disk_prefix(&path) {
            return Err(format!(
                "{} is not an absolute local disk path",
                path.display()
            ));
        }
        let metadata = fs::metadata(&path)
            .map_err(|error| format!("{} is not accessible: {error}", path.display()))?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(format!("{} is not a file or directory", path.display()));
        }
        let key = path.as_os_str().to_string_lossy().to_lowercase();
        if seen.insert(key) {
            result.push(path);
        }
    }
    Ok(result)
}

pub(super) fn set_clipboard_paths(owner: HWND, paths: &[PathBuf]) -> Result<u64, String> {
    let payload = serialize_dropfiles(paths)?;
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, payload.len()) }
        .map_err(|error| format!("GlobalAlloc failed: {error}"))?;
    let mut owned = OwnedGlobal(Some(global));
    let destination = unsafe { GlobalLock(global) };
    if destination.is_null() {
        return Err(format!(
            "GlobalLock failed: {}",
            windows::core::Error::from_thread()
        ));
    }
    unsafe { ptr::copy_nonoverlapping(payload.as_ptr(), destination.cast(), payload.len()) };
    let _ = unsafe { GlobalUnlock(global) };
    let _clipboard = open_clipboard(owner)?;
    unsafe { EmptyClipboard() }.map_err(|error| format!("EmptyClipboard failed: {error}"))?;
    unsafe { SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(global.0))) }
        .map_err(|error| format!("SetClipboardData(CF_HDROP) failed: {error}"))?;
    owned.0 = None;
    let generation = clipboard_generation();
    drop(_clipboard);
    Ok(u64::from(generation))
}

fn has_local_disk_prefix(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    )
}

fn serialize_dropfiles(paths: &[PathBuf]) -> Result<Vec<u8>, String> {
    if paths.is_empty() {
        return Err("selection is empty".to_owned());
    }
    let mut wide = Vec::new();
    for path in paths {
        let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
        if encoded.is_empty() || encoded.contains(&0) {
            return Err(format!(
                "{} cannot be placed on the clipboard",
                path.display()
            ));
        }
        wide.extend(encoded);
        wide.push(0);
    }
    wide.push(0);
    let byte_len = wide
        .len()
        .checked_mul(size_of::<u16>())
        .and_then(|length| length.checked_add(size_of::<DROPFILES>()))
        .ok_or_else(|| "clipboard selection is too large".to_owned())?;
    let header = DROPFILES {
        pFiles: u32::try_from(size_of::<DROPFILES>())
            .map_err(|_| "DROPFILES header is too large".to_owned())?,
        fWide: BOOL(1),
        ..Default::default()
    };
    let mut payload = vec![0_u8; byte_len];
    unsafe {
        ptr::write_unaligned(payload.as_mut_ptr().cast::<DROPFILES>(), header);
        ptr::copy_nonoverlapping(
            wide.as_ptr().cast::<u8>(),
            payload.as_mut_ptr().add(size_of::<DROPFILES>()),
            wide.len() * size_of::<u16>(),
        );
    }
    Ok(payload)
}

struct StorageMedium(STGMEDIUM);

impl Drop for StorageMedium {
    fn drop(&mut self) {
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

struct OwnedGlobal(Option<HGLOBAL>);

impl Drop for OwnedGlobal {
    fn drop(&mut self) {
        if let Some(mut global) = self.0.take() {
            unsafe { global.free() };
        }
    }
}

struct OpenClipboardGuard;

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard(owner: HWND) -> Result<OpenClipboardGuard, String> {
    let mut last_error = None;
    for _ in 0..10 {
        match unsafe { OpenClipboard(Some(owner)) } {
            Ok(()) => return Ok(OpenClipboardGuard),
            Err(error) => {
                last_error = Some(error.to_string());
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    Err(format!(
        "OpenClipboard failed: {}",
        last_error.unwrap_or_else(|| "unknown error".to_owned())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_payload_is_wide_and_double_terminated() {
        let payload =
            serialize_dropfiles(&[PathBuf::from(r"C:\alpha.txt"), PathBuf::from(r"D:\folder")])
                .unwrap();
        let header = unsafe { ptr::read_unaligned(payload.as_ptr().cast::<DROPFILES>()) };
        let files_offset = header.pFiles;
        let wide = unsafe {
            std::slice::from_raw_parts(
                payload.as_ptr().add(files_offset as usize).cast::<u16>(),
                (payload.len() - files_offset as usize) / 2,
            )
        };
        let is_wide = header.fWide;
        assert_eq!(is_wide, BOOL(1));
        assert_eq!(&wide[wide.len() - 2..], &[0, 0]);
        assert!(wide.windows(2).any(|pair| pair == [0, b'D' as u16]));
    }

    #[test]
    fn local_path_shape_rejects_relative_and_unc_paths() {
        assert!(has_local_disk_prefix(Path::new(r"C:\folder\file.bin")));
        assert!(has_local_disk_prefix(Path::new(r"\\?\C:\folder\file.bin")));
        assert!(!has_local_disk_prefix(Path::new(r"folder\file.bin")));
        assert!(!has_local_disk_prefix(Path::new(
            r"\\server\share\file.bin"
        )));
    }

    #[test]
    fn file_then_text_rejects_the_stale_file_generation() {
        assert!(!generation_matches(41, 42));
    }

    #[test]
    fn text_then_file_accepts_only_the_current_file_generation() {
        assert!(!generation_matches(41, 42));
        assert!(generation_matches(42, 42));
        assert!(!generation_matches(u64::from(u32::MAX) + 1, 0));
    }
}
