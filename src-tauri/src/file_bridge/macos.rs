mod clipboard;
mod native;
mod state;
mod types;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::{Receiver, unbounded};
use objc2::rc::autoreleasepool;
use objc2_foundation::MainThreadMarker;
use tauri::AppHandle;

use self::state::BridgeCore;
use super::ClipboardGeneration;

pub use types::*;

static NEXT_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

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

    pub fn clipboard_observation() -> Result<(ClipboardGeneration, bool), String> {
        clipboard::read_observation().and_then(|(change_count, contains_files)| {
            Ok((normalize_generation(change_count)?, contains_files))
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
        let app = self.app.clone();
        let scheduled_at = std::time::Instant::now();
        core.note_start_stage(&drag_id, "mac.drag_scheduled");
        crate::diagnostics::event(
            "mac.drag_scheduled",
            serde_json::json!({
                "drag_id": drag_id,
                "items": offer.items.len(),
            }),
        );
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            let failure_core = Arc::clone(&core);
            let result = app
                .run_on_main_thread(move || {
                    autoreleasepool(|_| {
                        crate::diagnostics::event(
                            "mac.drag_dispatch",
                            serde_json::json!({
                                "drag_id": native_drag_id,
                                "delay_ms": scheduled_at.elapsed().as_millis(),
                            }),
                        );
                        let result = MainThreadMarker::new()
                            .ok_or_else(|| {
                                "macOS main-thread dispatch ran off the main thread".to_owned()
                            })
                            .and_then(|mtm| {
                                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
                                        native::begin_drag(
                                            mtm,
                                            bridge_id,
                                            Arc::clone(&core),
                                            offer,
                                            prepared,
                                        )
                                    }))
                                })) {
                                    Ok(Ok(result)) => result,
                                    Ok(Err(error)) => Err(match error {
                                        Some(error) => {
                                            format!(
                                                "macOS rejected native drag initiation: {error}"
                                            )
                                        }
                                        None => "macOS rejected native drag initiation".to_owned(),
                                    }),
                                    Err(_) => {
                                        Err("macOS native drag initiation panicked".to_owned())
                                    }
                                }
                            });
                        if let Err(error) = result {
                            crate::diagnostics::event(
                                "mac.drag_start_failed",
                                serde_json::json!({
                                    "drag_id": native_drag_id,
                                    "reason_category": "native_start_failed",
                                }),
                            );
                            native::discard_drag(bridge_id, &native_drag_id);
                            core.abort_start(&native_drag_id, error);
                        }
                    })
                })
                .map_err(|error| format!("could not schedule macOS drag initiation: {error}"));
            if let Err(error) = result {
                failure_core.abort_start(&drag_id, error);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            if let Some(stage) = failure_core.expire_start(&drag_id) {
                crate::diagnostics::event(
                    "mac.drag_timeout",
                    serde_json::json!({
                        "drag_id": drag_id,
                        "last_stage": stage,
                        "delay_ms": scheduled_at.elapsed().as_millis(),
                    }),
                );
                let _ = app.run_on_main_thread(move || {
                    native::cancel_drag(bridge_id, &drag_id);
                });
            }
        });
        Ok(())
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
        let result = self.core.fail_drag(drag_id, error.into());
        let drag_id = drag_id.to_owned();
        let bridge_id = self.id;
        self.app
            .run_on_main_thread(move || native::cancel_drag(bridge_id, &drag_id))
            .map_err(|error| format!("could not cancel macOS drag session: {error}"))?;
        result
    }

    pub fn shutdown(&self, error: impl Into<String>) {
        self.core.shutdown(error.into());
        let bridge_id = self.id;
        let _ = self
            .app
            .run_on_main_thread(move || native::cancel_all(bridge_id));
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
