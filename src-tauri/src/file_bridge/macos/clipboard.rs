use std::path::PathBuf;

use objc2::ClassType;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardURLReadingFileURLsOnlyKey,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL};

use crate::pasteboard::{self, Pasteboard};

pub(super) fn read_observation() -> Result<(isize, bool), String> {
    pasteboard::access(|state| observe(&NSPasteboard::generalPasteboard(), state))
}

fn observe(board: &NSPasteboard, state: &mut Pasteboard) -> Result<(isize, bool), String> {
    for _ in 0..3 {
        let before = board.changeCount();
        if let Some(cached) = state.observation
            && before == cached.0
        {
            return Ok(cached);
        }
        let Some(items) = board.pasteboardItems() else {
            continue;
        };
        if items.is_empty() {
            state.observation = None;
            if before == board.changeCount() {
                return Ok((before, false));
            }
            continue;
        }
        let contains_files = items.iter().any(|item| {
            let types = item.types();
            types.containsObject(unsafe { NSPasteboardTypeFileURL })
                || types.containsObject(objc2_foundation::ns_string!("NSFilenamesPboardType"))
        });
        if before == board.changeCount() {
            state.observation = Some((before, contains_files));
            return Ok((before, contains_files));
        }
    }
    Err("clipboard changed while its generation was sampled".to_owned())
}

pub(super) fn read_snapshot() -> Result<(isize, Vec<PathBuf>), String> {
    pasteboard::access(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        for _ in 0..3 {
            let before = pasteboard.changeCount();
            let paths = read_paths_from(&pasteboard);
            let after = pasteboard.changeCount();
            if before == after {
                return Ok((after, paths));
            }
        }
        Err("clipboard changed while filesystem URLs were being read".to_owned())
    })
}

pub(super) fn set_paths(paths: &[PathBuf]) -> Result<isize, String> {
    pasteboard::access(|_| {
        if paths.is_empty() {
            return Err("clipboard path list must not be empty".to_owned());
        }
        let mut writers = Vec::<Retained<ProtocolObject<dyn NSPasteboardWriting>>>::new();
        for path in paths {
            if !path.is_absolute() {
                return Err(format!(
                    "clipboard path must be absolute: {}",
                    path.display()
                ));
            }
            let path = path.to_str().ok_or_else(|| {
                format!("clipboard path is not valid Unicode: {}", path.display())
            })?;
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            writers.push(ProtocolObject::from_retained(url));
        }
        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        let objects = NSArray::from_retained_slice(&writers);
        if pasteboard.writeObjects(&objects) {
            Ok(pasteboard.changeCount())
        } else {
            Err("NSPasteboard rejected filesystem URLs".to_owned())
        }
    })
}

fn read_paths_from(pasteboard: &NSPasteboard) -> Vec<PathBuf> {
    let classes = NSArray::from_slice(&[NSURL::class()]);
    let file_urls_only = NSNumber::new_bool(true);
    let options = NSDictionary::from_slices(
        &[unsafe { NSPasteboardURLReadingFileURLsOnlyKey }],
        &[file_urls_only.as_ref()],
    );
    let objects = unsafe { pasteboard.readObjectsForClasses_options(&classes, Some(&options)) };
    let Some(objects) = objects else {
        return Vec::new();
    };
    objects
        .iter()
        .filter_map(|object| object.downcast::<NSURL>().ok())
        .filter(|url| url.isFileURL())
        .filter_map(|url| url.path().map(|path| PathBuf::from(path.to_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::NSPasteboardTypeString;
    use objc2_foundation::ns_string;

    #[test]
    fn private_pasteboard_switches_between_text_and_files_without_stale_types() {
        pasteboard::access(|_| {
            let board = NSPasteboard::pasteboardWithUniqueName();
            let mut state = Pasteboard::default();
            let url = NSURL::fileURLWithPath(ns_string!("/tmp/test.txt"));
            let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*url);
            let files = NSArray::from_slice(&[writer]);
            for _ in 0..50 {
                board.clearContents();
                assert!(!observe(&board, &mut state)?.1);
                assert!(
                    board.setString_forType(ns_string!("test"), unsafe { NSPasteboardTypeString })
                );
                let expected = (board.changeCount(), false);
                assert_eq!(observe(&board, &mut state)?, expected);
                assert_eq!(observe(&board, &mut state)?, expected);
                board.clearContents();
                assert!(board.writeObjects(&files));
                assert_eq!(observe(&board, &mut state)?, (board.changeCount(), true));
                assert_eq!(
                    read_paths_from(&board),
                    vec![PathBuf::from("/tmp/test.txt")]
                );
            }
            let _: () = unsafe { objc2::msg_send![&*board, releaseGlobally] };
            Ok(())
        })
        .unwrap();
    }
}
