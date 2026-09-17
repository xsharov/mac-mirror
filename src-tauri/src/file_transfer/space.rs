use std::path::Path;

use super::TransferError;

pub(super) fn ensure_available(path: &Path, required: u64) -> Result<(), TransferError> {
    if required == 0 {
        return Ok(());
    }
    let available = available_space(path)?;
    ensure_capacity(available, required)
}

fn ensure_capacity(available: u64, required: u64) -> Result<(), TransferError> {
    if available < required {
        Err(TransferError::InsufficientSpace {
            required,
            available,
        })
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn available_space(path: &Path) -> Result<u64, TransferError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_core::PCWSTR;

    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut available = 0_u64;
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None)
            .map_err(|error| std::io::Error::other(error.to_string()))?
    };
    Ok(available)
}

#[cfg(target_os = "macos")]
fn available_space(path: &Path) -> Result<u64, TransferError> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| TransferError::InvalidPath(path.display().to_string()))?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let stats = unsafe { stats.assume_init() };
    let available = (stats.f_bavail as u128)
        .saturating_mul(stats.f_frsize as u128)
        .min(u64::MAX as u128) as u64;
    Ok(available)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn available_space(_path: &Path) -> Result<u64, TransferError> {
    Ok(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_when_remaining_bytes_exceed_available_space() {
        let result = ensure_capacity(9, 10);
        assert!(matches!(
            result,
            Err(TransferError::InsufficientSpace {
                required: 10,
                available: 9
            })
        ));
    }
}
