use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, TryLockError};

use objc2::{exception, rc::autoreleasepool, runtime::ProtocolObject};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardContentsOptions, NSPasteboardItem, NSPasteboardTypeString,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSString, ns_string};

#[derive(Default)]
pub(crate) struct Pasteboard {
    pub observation: Option<(isize, bool)>,
}

static GENERAL: Mutex<Pasteboard> = Mutex::new(Pasteboard { observation: None });

fn login_code_type() -> &'static NSString {
    ns_string!("local.macmirror.desktop.pairing-code")
}

pub(crate) fn can_share(board: &NSPasteboard) -> bool {
    board
        .types()
        .is_some_and(|types| !types.containsObject(login_code_type()))
}

pub(crate) fn copy_login_code(code: &str) -> Result<(), String> {
    access(|_| write_login_code(&NSPasteboard::generalPasteboard(), code))
}

fn write_login_code(board: &NSPasteboard, code: &str) -> Result<(), String> {
    if code.len() != 32 || !code.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid pairing code.".into());
    }
    let item = NSPasteboardItem::new();
    if !item.setString_forType(ns_string!(""), login_code_type())
        || !item.setString_forType(ns_string!(""), ns_string!("org.nspasteboard.ConcealedType"))
        || !item.setString_forType(&NSString::from_str(code), unsafe { NSPasteboardTypeString })
    {
        return Err("Could not prepare the pairing code for copying.".into());
    }
    let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*item);
    board.prepareForNewContentsWithOptions(NSPasteboardContentsOptions::CurrentHostOnly);
    if !board.writeObjects(&NSArray::from_slice(&[writer])) {
        return Err("Could not copy the pairing code.".into());
    }
    Ok(())
}

fn guarded<T>(
    state: &mut Pasteboard,
    operation: impl FnOnce(&mut Pasteboard) -> Result<T, String>,
) -> Result<T, String> {
    autoreleasepool(|_| {
        exception::catch(AssertUnwindSafe(|| operation(state))).unwrap_or_else(|_| {
            state.observation = None;
            crate::diagnostics::event("clipboard.exception", serde_json::json!({}));
            Err("macOS pasteboard operation failed".to_owned())
        })
    })
}

pub(crate) fn access<T>(
    operation: impl FnOnce(&mut Pasteboard) -> Result<T, String>,
) -> Result<T, String> {
    let mut state = GENERAL.lock().unwrap_or_else(|error| error.into_inner());
    guarded(&mut state, operation)
}

pub(crate) fn try_access<T>(
    operation: impl FnOnce(&mut Pasteboard) -> Result<T, String>,
) -> Option<Result<T, String>> {
    let mut state = match GENERAL.try_lock() {
        Ok(state) => state,
        Err(TryLockError::WouldBlock) => return None,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
    };
    Some(guarded(&mut state, operation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::runtime::AnyObject;

    #[test]
    fn pairing_code_is_pasteable_but_excluded_from_clipboard_sharing() {
        access(|_| {
            let board = NSPasteboard::pasteboardWithUniqueName();
            let text = unsafe { NSPasteboardTypeString };
            let code = "0123456789abcdef".repeat(2);
            write_login_code(&board, &code)?;
            assert!(!can_share(&board));
            assert_eq!(board.stringForType(text).unwrap().to_string(), code);
            assert!(write_login_code(&board, "invalid").is_err());
            assert!(!can_share(&board));
            board.clearContents();
            assert!(board.setString_forType(ns_string!("regular copy"), text));
            assert!(can_share(&board));
            let _: () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn appkit_range_exception_is_contained_and_the_next_access_succeeds() {
        let failed = access(|state| {
            state.observation = Some((4, true));
            let array = NSArray::<NSString>::new();
            let _: *mut AnyObject = unsafe { objc2::msg_send![&*array, objectAtIndex: 0usize] };
            Ok(())
        });
        assert_eq!(failed.unwrap_err(), "macOS pasteboard operation failed");
        assert!(access(|state| Ok(state.observation)).unwrap().is_none());
    }

    #[test]
    fn engine_does_not_wait_behind_a_clipboard_worker() {
        access(|_| {
            let result = std::thread::spawn(|| try_access(|_| Ok(())))
                .join()
                .unwrap();
            assert!(result.is_none());
            Ok(())
        })
        .unwrap();
    }
}
