use std::path::PathBuf;

use objc2::ClassType;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardURLReadingFileURLsOnlyKey, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL};

pub(super) fn read_observation() -> Result<(isize, bool), String> {
    autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        let classes = NSArray::from_slice(&[NSURL::class()]);
        let file_urls_only = NSNumber::new_bool(true);
        let options = NSDictionary::from_slices(
            &[unsafe { NSPasteboardURLReadingFileURLsOnlyKey }],
            &[file_urls_only.as_ref()],
        );
        for _ in 0..3 {
            let before = pasteboard.changeCount();
            let contains_files =
                unsafe { pasteboard.canReadObjectForClasses_options(&classes, Some(&options)) };
            let after = pasteboard.changeCount();
            if before == after {
                return Ok((after, contains_files));
            }
        }
        Err("clipboard changed while its generation was sampled".to_owned())
    })
}

pub(super) fn read_snapshot() -> Result<(isize, Vec<PathBuf>), String> {
    autoreleasepool(|_| {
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
    autoreleasepool(|_| {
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
