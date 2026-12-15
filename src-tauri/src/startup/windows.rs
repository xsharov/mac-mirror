use crate::{engine::boot::channel::Key, model::DeviceId};
use windows::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    },
};
use windows_core::{PCWSTR, PWSTR};

fn target(id: DeviceId) -> Vec<u16> {
    format!("local.macmirror.desktop/login/{id}\0")
        .encode_utf16()
        .collect()
}

pub(crate) fn login_key(id: DeviceId) -> Result<Option<Key>, String> {
    let name = target(id);
    let mut record = std::ptr::null_mut();
    let result = unsafe { CredReadW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None, &mut record) };
    if let Err(error) = result {
        if error.code() == ERROR_NOT_FOUND.to_hresult() {
            return Ok(None);
        }
        return Err(format!(
            "Cannot read the Mac pairing from Windows Credential Manager: {error}"
        ));
    }
    unsafe {
        let data = (*record).CredentialBlob;
        let key = if !data.is_null() && (*record).CredentialBlobSize == 32 {
            Some(data.cast::<Key>().read())
        } else {
            None
        };
        CredFree(record.cast());
        key.map(Some)
            .ok_or_else(|| "Invalid login pairing. Enter the code again.".into())
    }
}

pub(crate) fn save_login_key(id: DeviceId, key: Option<Key>) -> Result<(), String> {
    let mut name = target(id);
    let result = match key {
        Some(mut key) => {
            let item = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(name.as_mut_ptr()),
                CredentialBlob: key.as_mut_ptr(),
                CredentialBlobSize: key.len() as u32,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            unsafe { CredWriteW(&item, 0) }
        }
        None => unsafe { CredDeleteW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None) }.or_else(
            |error| {
                if error.code() == ERROR_NOT_FOUND.to_hresult() {
                    Ok(())
                } else {
                    Err(error)
                }
            },
        ),
    };
    result.map_err(|error| {
        format!("Cannot update the Mac pairing in Windows Credential Manager: {error}")
    })
}
