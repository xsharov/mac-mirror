mod clipboard;
mod native;
mod state;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::{Receiver, bounded, unbounded};
use objc2::rc::autoreleasepool;
use objc2_foundation::MainThreadMarker;
use tauri::AppHandle;

use self::state::BridgeCore;
use super::ClipboardGeneration;

static NEXT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragItem {
    pub promise_id: String,
    pub display_name: String,
    pub content_type: String,
    pub is_directory: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragOffer {
    pub drag_id: String,
    pub items: Vec<DragItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromiseDestination {
    pub promise_id: String,
    pub destination_url: String,
    pub destination_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    pub generation: ClipboardGeneration,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOperation {
    None,
    Copy,
    Move,
    Link,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacFileBridgeEvent {
    Started {
        drag_id: String,
    },
    Dropped {
        drag_id: String,
        destinations: Vec<PromiseDestination>,
    },
    Cancelled {
        drag_id: String,
    },
    Ended {
        drag_id: String,
        operation: DragOperation,
    },
    Failed {
        drag_id: String,
        promise_id: Option<String>,
        error: String,
    },
}

#[derive(Clone)]
pub struct MacFileBridge {
    id: u64,
    app: AppHandle,
    core: Arc<BridgeCore>,
    event_rx: Receiver<MacFileBridgeEvent>,
}

impl MacFileBridge {
    pub fn new(app: AppHandle, source_window_label: impl Into<String>) -> Self {
        let (event_tx, event_rx) = unbounded();
        let _ = source_window_label.into();
        Self {
            id: NEXT_BRIDGE_ID.fetch_add(1, Ordering::Relaxed),
            app,
            core: Arc::new(BridgeCore::new(event_tx)),
            event_rx,
        }
    }

    pub fn event_receiver(&self) -> Receiver<MacFileBridgeEvent> {
        self.event_rx.clone()
    }

    pub fn try_recv_event(&self) -> Option<MacFileBridgeEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn read_clipboard_paths(&self) -> Result<Vec<PathBuf>, String> {
        self.read_clipboard_snapshot()
            .map(|snapshot| snapshot.paths)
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

    pub fn set_clipboard_paths(&self, paths: &[PathBuf]) -> Result<ClipboardGeneration, String> {
        autoreleasepool(|_| clipboard::set_paths(paths).and_then(normalize_generation))
    }

    pub fn begin_drag(&self, offer: DragOffer) -> Result<(), String> {
        validate_offer(&offer)?;
        let prepared = self.core.reserve(&offer)?;
        let drag_id = offer.drag_id.clone();
        let bridge_id = self.id;
        let core = Arc::clone(&self.core);
        let native_drag_id = drag_id.clone();
        let result = self.run_on_main(move |mtm| {
            autoreleasepool(|_| {
                let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
                        native::begin_drag(mtm, bridge_id, core, offer, prepared)
                    }))
                })) {
                    Ok(Ok(result)) => result,
                    Ok(Err(error)) => Err(match error {
                        Some(error) => format!("macOS rejected native drag initiation: {error}"),
                        None => "macOS rejected native drag initiation".to_owned(),
                    }),
                    Err(_) => Err("macOS native drag initiation panicked".to_owned()),
                };
                if result.is_err() {
                    native::discard_drag(bridge_id, &native_drag_id);
                }
                result
            })
        });
        if let Err(error) = &result {
            self.core.abort_start(&drag_id, error.clone());
        }
        result
    }

    pub fn complete_promise(
        &self,
        drag_id: &str,
        promise_id: &str,
        destination: &Path,
    ) -> Result<(), String> {
        self.core
            .finish_promise(drag_id, promise_id, destination, Ok(()))
    }

    pub fn fail_promise(
        &self,
        drag_id: &str,
        promise_id: &str,
        destination: &Path,
        error: impl Into<String>,
    ) -> Result<(), String> {
        self.core
            .finish_promise(drag_id, promise_id, destination, Err(error.into()))
    }

    pub fn fail_drag(&self, drag_id: &str, error: impl Into<String>) -> Result<(), String> {
        self.core.fail_drag(drag_id, error.into())
    }

    pub fn shutdown(&self, error: impl Into<String>) {
        self.core.shutdown(error.into());
    }

    fn run_on_main<T: Send + 'static>(
        &self,
        operation: impl FnOnce(MainThreadMarker) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        if let Some(mtm) = MainThreadMarker::new() {
            return operation(mtm);
        }
        let (result_tx, result_rx) = bounded(1);
        self.app
            .run_on_main_thread(move || {
                let result = MainThreadMarker::new()
                    .ok_or_else(|| "macOS main-thread dispatch ran off the main thread".to_owned())
                    .and_then(operation);
                let _ = result_tx.send(result);
            })
            .map_err(|error| format!("could not schedule macOS drag initiation: {error}"))?;
        result_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "macOS drag initiation did not run on the main thread".to_owned())?
    }
}

fn normalize_generation(change_count: isize) -> Result<ClipboardGeneration, String> {
    ClipboardGeneration::try_from(change_count).map_err(str::to_owned)
}

fn validate_offer(offer: &DragOffer) -> Result<(), String> {
    if offer.drag_id.trim().is_empty() {
        return Err("drag id must not be empty".to_owned());
    }
    if offer.items.is_empty() {
        return Err("drag offer must contain at least one item".to_owned());
    }
    let mut ids = HashSet::new();
    for item in &offer.items {
        if item.promise_id.trim().is_empty() {
            return Err("promise id must not be empty".to_owned());
        }
        if !ids.insert(&item.promise_id) {
            return Err(format!("duplicate promise id {}", item.promise_id));
        }
        if item.content_type.trim().is_empty() {
            return Err(format!("promise {} has no content type", item.promise_id));
        }
        if item.display_name.is_empty()
            || matches!(item.display_name.as_str(), "." | "..")
            || item.display_name.contains(['/', '\\', '\0'])
        {
            return Err(format!(
                "invalid display name for promise {}",
                item.promise_id
            ));
        }
    }
    Ok(())
}
