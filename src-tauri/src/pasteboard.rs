use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, TryLockError};

use objc2::{exception, rc::autoreleasepool};

#[derive(Default)]
pub(crate) struct Pasteboard {
    pub observation: Option<(isize, bool)>,
}

static GENERAL: Mutex<Pasteboard> = Mutex::new(Pasteboard { observation: None });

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
    use objc2_foundation::{NSArray, NSString};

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
