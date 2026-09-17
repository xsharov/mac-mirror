mod clipboard;
mod shelf;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::rc::autoreleasepool;
use objc2_foundation::MainThreadMarker;
use tauri::AppHandle;

use super::{ClipboardGeneration, FileShelfItem};

static NEXT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    pub generation: ClipboardGeneration,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone)]
pub struct MacFileBridge {
    id: u64,
    app: AppHandle,
}

impl MacFileBridge {
    pub fn new(app: AppHandle, _source_window_label: impl Into<String>) -> Self {
        Self {
            id: NEXT_BRIDGE_ID.fetch_add(1, Ordering::Relaxed),
            app,
        }
    }

    pub fn read_clipboard_snapshot(&self) -> Result<ClipboardSnapshot, String> {
        autoreleasepool(|_| {
            clipboard::read_snapshot().and_then(|(change_count, paths)| {
                Ok(ClipboardSnapshot {
                    generation: normalize_generation(change_count)?,
                    paths,
                })
            })
        })
    }

    pub fn clipboard_observation() -> Result<(ClipboardGeneration, bool), String> {
        clipboard::read_observation().and_then(|(change_count, contains_files)| {
            Ok((normalize_generation(change_count)?, contains_files))
        })
    }

    pub fn set_clipboard_paths(&self, paths: &[PathBuf]) -> Result<ClipboardGeneration, String> {
        autoreleasepool(|_| clipboard::set_paths(paths).and_then(normalize_generation))
    }

    pub fn show_file_shelf(
        &self,
        transfer_id: &str,
        items: &[FileShelfItem],
    ) -> Result<(), String> {
        if transfer_id.is_empty() || items.is_empty() {
            return Err("a file shelf needs a transfer id and at least one item".to_owned());
        }
        let transfer_id = transfer_id.to_owned();
        let items = items.to_vec();
        self.dispatch_shelf(move |mtm, bridge_id| shelf::show(mtm, bridge_id, transfer_id, items))
    }

    pub fn update_file_shelf(
        &self,
        transfer_id: &str,
        completed_bytes: u64,
        total_bytes: u64,
    ) -> Result<(), String> {
        let transfer_id = transfer_id.to_owned();
        self.dispatch_shelf(move |_, bridge_id| {
            shelf::update(bridge_id, &transfer_id, completed_bytes, total_bytes)
        })
    }

    pub fn complete_file_shelf(&self, transfer_id: &str, paths: &[PathBuf]) -> Result<(), String> {
        if paths.is_empty() || paths.iter().any(|path| !path.is_absolute()) {
            return Err("received shelf files must have absolute local paths".to_owned());
        }
        let transfer_id = transfer_id.to_owned();
        let paths = paths.to_vec();
        self.dispatch_shelf(move |_, bridge_id| shelf::complete(bridge_id, &transfer_id, paths))
    }

    pub fn fail_file_shelf(&self, transfer_id: &str, error: &str) -> Result<(), String> {
        let transfer_id = transfer_id.to_owned();
        let error = error.to_owned();
        self.dispatch_shelf(move |_, bridge_id| shelf::fail(bridge_id, &transfer_id, &error))
    }

    pub fn shutdown(&self) {
        let _ = self.dispatch_shelf(|_, bridge_id| shelf::close_all(bridge_id));
    }

    fn dispatch_shelf(
        &self,
        operation: impl FnOnce(MainThreadMarker, u64) + Send + 'static,
    ) -> Result<(), String> {
        let bridge_id = self.id;
        self.app
            .run_on_main_thread(move || {
                autoreleasepool(|_| {
                    if let Some(mtm) = MainThreadMarker::new() {
                        operation(mtm, bridge_id);
                    }
                })
            })
            .map_err(|error| format!("could not update the received files window: {error}"))
    }
}

fn normalize_generation(change_count: isize) -> Result<ClipboardGeneration, String> {
    ClipboardGeneration::try_from(change_count).map_err(str::to_owned)
}
