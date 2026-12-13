use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{
        Once,
        atomic::{AtomicBool, Ordering},
    },
};

use objc2::MainThreadMarker;
use objc2_core_foundation::{
    CFDictionary, CFNotificationCenter, CFNotificationSuspensionBehavior, CFRetained, CFString,
    CFType,
};

static RUSSIAN: AtomicBool = AtomicBool::new(false);
static OBSERVER: Once = Once::new();

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyInputSourceID: *const CFString;
    static kTISNotifySelectedKeyboardInputSourceChanged: *const CFString;
    fn TISCopyCurrentKeyboardInputSource() -> Option<NonNull<CFType>>;
    fn TISGetInputSourceProperty(source: &CFType, property: &CFString) -> *const CFType;
}

pub(crate) fn is_russian() -> bool {
    RUSSIAN.load(Ordering::Relaxed)
}

pub(crate) fn start() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    OBSERVER.call_once(|| {
        let Some(center) = CFNotificationCenter::distributed_center() else {
            return;
        };
        let Some(name) = (unsafe { kTISNotifySelectedKeyboardInputSourceChanged.as_ref() }) else {
            return;
        };
        unsafe {
            center.add_observer(
                ptr::addr_of!(RUSSIAN).cast(),
                Some(input_source_changed),
                Some(name),
                ptr::null(),
                CFNotificationSuspensionBehavior::DeliverImmediately,
            );
        }
        refresh(main);
    });
}

unsafe extern "C-unwind" fn input_source_changed(
    _: *mut CFNotificationCenter,
    _: *mut c_void,
    _: *const CFString,
    _: *const c_void,
    _: *const CFDictionary,
) {
    if let Some(main) = MainThreadMarker::new() {
        refresh(main);
    }
}

fn refresh(_: MainThreadMarker) {
    let russian = unsafe {
        TISCopyCurrentKeyboardInputSource().is_some_and(|source| {
            let source = CFRetained::from_raw(source);
            let identifier = kTISPropertyInputSourceID
                .as_ref()
                .and_then(|key| TISGetInputSourceProperty(&source, key).as_ref());
            is_standard_russian(identifier)
        })
    };
    RUSSIAN.store(russian, Ordering::Relaxed);
}

fn is_standard_russian(identifier: Option<&CFType>) -> bool {
    identifier
        .and_then(CFType::downcast_ref::<CFString>)
        .is_some_and(|name| *name == *CFString::from_static_str("com.apple.keylayout.Russian"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_standard_russian_needs_the_pc_mapping() {
        assert!(!is_standard_russian(None));
        for (name, expected) in [
            ("com.apple.keylayout.Russian", true),
            ("com.apple.keylayout.RussianWin", false),
            ("com.apple.keylayout.Russian-Phonetic", false),
            ("com.apple.keylayout.ABC", false),
        ] {
            let identifier = CFString::from_static_str(name);
            assert_eq!(is_standard_russian(Some(&identifier)), expected);
        }
    }
}
