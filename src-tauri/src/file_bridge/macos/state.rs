use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use crossbeam_channel::{Receiver, Sender, bounded};

use super::{DragItem, DragOffer, DragOperation, MacFileBridgeEvent, PromiseDestination};

pub(super) struct BridgeCore {
    event_tx: Sender<MacFileBridgeEvent>,
    state: Mutex<CoreState>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::unbounded;

    fn offer() -> DragOffer {
        DragOffer {
            drag_id: "drag-1".to_owned(),
            items: vec![DragItem {
                promise_id: "drag-1:0".to_owned(),
                display_name: "report.txt".to_owned(),
                content_type: "public.data".to_owned(),
                is_directory: false,
            }],
        }
    }

    #[test]
    fn cancelled_pending_dispatch_cannot_start_native_drag() {
        let (event_tx, _) = unbounded();
        let core = BridgeCore::new(event_tx);
        let offer = offer();
        let pending = core.reserve(&offer).unwrap();
        assert!(core.can_start(&offer.drag_id));

        core.fail_drag(&offer.drag_id, "transfer cancelled".to_owned())
            .unwrap();

        assert!(!core.can_start(&offer.drag_id));
        assert_eq!(
            pending[0].completion_rx.try_recv().unwrap(),
            Err("transfer cancelled".to_owned())
        );
        core.abort_start(&offer.drag_id, "cancelled before initiation".to_owned());
        assert!(!core.contains_drag(&offer.drag_id));
        assert!(core.reserve(&offer).is_ok());
    }

    #[test]
    fn finder_completion_preserves_exact_destination_after_drag_session_ends() {
        let (event_tx, event_rx) = unbounded();
        let core = BridgeCore::new(event_tx);
        let offer = offer();
        let pending = core.reserve(&offer).unwrap();
        let destination = PromiseDestination {
            promise_id: offer.items[0].promise_id.clone(),
            destination_url: "file:///tmp/Desktop/report.txt".to_owned(),
            destination_path: "/tmp/Desktop/report.txt".into(),
        };

        core.ended(&offer.drag_id, DragOperation::Copy);
        core.register_destination(&offer.drag_id, destination.clone())
            .unwrap();
        assert!(event_rx.try_iter().any(|event| matches!(event,
            MacFileBridgeEvent::Dropped { destinations, .. } if destinations == vec![destination.clone()]
        )));
        core.finish_promise(
            &offer.drag_id,
            &destination.promise_id,
            &destination.destination_path,
            Ok(()),
        )
        .unwrap();
        assert_eq!(pending[0].completion_rx.try_recv().unwrap(), Ok(()));
        core.handler_finished(&offer.drag_id, &destination.promise_id);
        assert!(!core.contains_drag(&offer.drag_id));
        assert!(core.reserve(&offer).is_ok());
    }

    #[test]
    fn failed_drag_releases_session_before_native_end_callback() {
        let (event_tx, _) = unbounded();
        let core = BridgeCore::new(event_tx);
        let first = offer();
        let pending = core.reserve(&first).unwrap();
        core.started(&first.drag_id);
        core.fail_drag(&first.drag_id, "disconnected".to_owned())
            .unwrap();
        assert_eq!(
            pending[0].completion_rx.recv().unwrap(),
            Err("disconnected".to_owned())
        );

        let mut next = offer();
        next.drag_id = "drag-2".to_owned();
        assert!(core.reserve(&next).is_ok());
        core.ended(&first.drag_id, DragOperation::None);
        assert!(core.can_start(&next.drag_id));
    }

    #[test]
    fn start_deadline_only_applies_until_appkit_confirms_session() {
        let (event_tx, event_rx) = unbounded();
        let core = BridgeCore::new(event_tx);
        let offer = offer();
        let _pending = core.reserve(&offer).unwrap();
        assert!(core.can_start(&offer.drag_id));
        assert!(event_rx.try_recv().is_err());

        core.started(&offer.drag_id);
        core.started(&offer.drag_id);
        assert!(!core.can_start(&offer.drag_id));
        assert_eq!(core.expire_start(&offer.drag_id), None);
        assert!(matches!(
            event_rx.try_recv().unwrap(),
            MacFileBridgeEvent::Started { .. }
        ));
        assert!(event_rx.try_recv().is_err());
    }

    #[test]
    fn start_timeout_reports_dispatch_stage_and_releases_reservation() {
        let (event_tx, event_rx) = unbounded();
        let core = BridgeCore::new(event_tx);
        let offer = offer();
        let pending = core.reserve(&offer).unwrap();
        core.note_start_stage(&offer.drag_id, "mac.drag_source_down");

        assert_eq!(
            core.expire_start(&offer.drag_id),
            Some("mac.drag_source_down")
        );
        assert!(!core.contains_drag(&offer.drag_id));
        assert!(
            pending[0]
                .completion_rx
                .recv()
                .unwrap()
                .unwrap_err()
                .contains("mac.drag_source_down")
        );
        assert!(
            matches!(event_rx.try_recv().unwrap(), MacFileBridgeEvent::Failed { error, .. }
            if error.contains("mac.drag_source_down"))
        );

        core.started(&offer.drag_id);
        assert!(event_rx.try_recv().is_err());
        assert_eq!(core.expire_start(&offer.drag_id), None);
        assert!(core.reserve(&offer).is_ok());
    }

    #[test]
    fn cancelled_start_does_not_emit_a_second_timeout_failure() {
        let (event_tx, event_rx) = unbounded();
        let core = BridgeCore::new(event_tx);
        let offer = offer();
        let _pending = core.reserve(&offer).unwrap();
        core.fail_drag(&offer.drag_id, "cancelled".to_owned())
            .unwrap();
        assert_eq!(core.expire_start(&offer.drag_id), None);
        assert_eq!(event_rx.try_iter().count(), 1);
    }
}

#[derive(Default)]
struct CoreState {
    active_session: Option<String>,
    drags: HashMap<String, CoreDrag>,
}

struct CoreDrag {
    order: Vec<String>,
    promises: HashMap<String, CorePromise>,
    dropped_emitted: bool,
    started: bool,
    ended: bool,
    start_stage: &'static str,
}

struct CorePromise {
    destination: Option<PromiseDestination>,
    completion_tx: Sender<Result<(), String>>,
    completion_sent: bool,
    handler_finished: bool,
}

pub(super) struct PreparedPromise {
    pub(super) item: DragItem,
    pub(super) completion_rx: Receiver<Result<(), String>>,
}

impl BridgeCore {
    pub(super) fn new(event_tx: Sender<MacFileBridgeEvent>) -> Self {
        Self {
            event_tx,
            state: Mutex::new(CoreState::default()),
        }
    }

    pub(super) fn reserve(&self, offer: &DragOffer) -> Result<Vec<PreparedPromise>, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "file bridge state is poisoned")?;
        if let Some(active) = &state.active_session {
            return Err(format!("native drag {active} is still active"));
        }
        if state.drags.contains_key(&offer.drag_id) {
            return Err(format!("drag {} already exists", offer.drag_id));
        }
        let mut promises = HashMap::new();
        let mut prepared = Vec::with_capacity(offer.items.len());
        for item in &offer.items {
            let (completion_tx, completion_rx) = bounded(1);
            promises.insert(
                item.promise_id.clone(),
                CorePromise {
                    destination: None,
                    completion_tx,
                    completion_sent: false,
                    handler_finished: false,
                },
            );
            prepared.push(PreparedPromise {
                item: item.clone(),
                completion_rx,
            });
        }
        state.active_session = Some(offer.drag_id.clone());
        state.drags.insert(
            offer.drag_id.clone(),
            CoreDrag {
                order: offer
                    .items
                    .iter()
                    .map(|item| item.promise_id.clone())
                    .collect(),
                promises,
                dropped_emitted: false,
                started: false,
                ended: false,
                start_stage: "mac.drag_reserved",
            },
        );
        Ok(prepared)
    }

    pub(super) fn started(&self, drag_id: &str) {
        let started = self.state.lock().is_ok_and(|mut state| {
            state.drags.get_mut(drag_id).is_some_and(|drag| {
                if drag.started || drag.ended {
                    return false;
                }
                drag.started = true;
                true
            })
        });
        if !started {
            return;
        }
        let _ = self.event_tx.send(MacFileBridgeEvent::Started {
            drag_id: drag_id.to_owned(),
        });
    }

    pub(super) fn can_start(&self, drag_id: &str) -> bool {
        self.state.lock().is_ok_and(|state| {
            state.active_session.as_deref() == Some(drag_id)
                && state.drags.get(drag_id).is_some_and(|drag| {
                    !drag.ended
                        && !drag.started
                        && drag
                            .promises
                            .values()
                            .all(|promise| !promise.completion_sent)
                })
        })
    }

    pub(super) fn note_start_stage(&self, drag_id: &str, stage: &'static str) {
        if let Ok(mut state) = self.state.lock()
            && let Some(drag) = state.drags.get_mut(drag_id)
            && !drag.started
            && !drag.ended
        {
            drag.start_stage = stage;
        }
    }

    pub(super) fn expire_start(&self, drag_id: &str) -> Option<&'static str> {
        let mut state = self.state.lock().ok()?;
        if state.active_session.as_deref() != Some(drag_id)
            || state
                .drags
                .get(drag_id)
                .is_none_or(|drag| drag.started || drag.ended)
        {
            return None;
        }
        let mut drag = state.drags.remove(drag_id)?;
        state.active_session = None;
        let stage = drag.start_stage;
        let error = format!("macOS did not start the native drag session (last stage: {stage})");
        for promise in drag.promises.values_mut() {
            if !promise.completion_sent {
                let _ = promise.completion_tx.send(Err(error.clone()));
                promise.completion_sent = true;
            }
        }
        drop(state);
        let _ = self.event_tx.send(MacFileBridgeEvent::Failed {
            drag_id: drag_id.to_owned(),
            promise_id: None,
            error,
        });
        Some(stage)
    }

    pub(super) fn register_destination(
        &self,
        drag_id: &str,
        destination: PromiseDestination,
    ) -> Result<(), String> {
        let event = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "file bridge state is poisoned")?;
            let drag = state
                .drags
                .get_mut(drag_id)
                .ok_or_else(|| format!("drag {drag_id} is no longer available"))?;
            let promise = drag
                .promises
                .get_mut(&destination.promise_id)
                .ok_or_else(|| format!("unknown promise {}", destination.promise_id))?;
            if promise.destination.is_some() {
                return Err(format!(
                    "promise {} was requested twice",
                    destination.promise_id
                ));
            }
            promise.destination = Some(destination);
            if !drag.dropped_emitted
                && drag
                    .order
                    .iter()
                    .all(|id| drag.promises[id].destination.is_some())
            {
                drag.dropped_emitted = true;
                Some(MacFileBridgeEvent::Dropped {
                    drag_id: drag_id.to_owned(),
                    destinations: drag
                        .order
                        .iter()
                        .filter_map(|id| drag.promises[id].destination.clone())
                        .collect(),
                })
            } else {
                None
            }
        };
        if let Some(event) = event {
            let _ = self.event_tx.send(event);
        }
        Ok(())
    }

    pub(super) fn finish_promise(
        &self,
        drag_id: &str,
        promise_id: &str,
        destination: &Path,
        result: Result<(), String>,
    ) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "file bridge state is poisoned")?;
        let drag = state
            .drags
            .get_mut(drag_id)
            .ok_or_else(|| format!("unknown drag {drag_id}"))?;
        let promise = drag
            .promises
            .get_mut(promise_id)
            .ok_or_else(|| format!("unknown promise {promise_id}"))?;
        let expected = promise
            .destination
            .as_ref()
            .ok_or_else(|| format!("promise {promise_id} has not been requested by Finder"))?;
        if expected.destination_path != destination {
            return Err(format!(
                "promise {promise_id} destination mismatch: expected {}, got {}",
                expected.destination_path.display(),
                destination.display()
            ));
        }
        if promise.completion_sent {
            return Err(format!("promise {promise_id} was already completed"));
        }
        promise
            .completion_tx
            .send(result)
            .map_err(|_| format!("Finder stopped waiting for promise {promise_id}"))?;
        promise.completion_sent = true;
        Ok(())
    }

    pub(super) fn handler_finished(&self, drag_id: &str, promise_id: &str) {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return,
        };
        let remove = if let Some(drag) = state.drags.get_mut(drag_id) {
            if let Some(promise) = drag.promises.get_mut(promise_id) {
                promise.handler_finished = true;
            }
            drag.ended
                && drag
                    .promises
                    .values()
                    .all(|promise| promise.handler_finished)
        } else {
            false
        };
        if remove {
            state.drags.remove(drag_id);
        }
    }

    pub(super) fn ended(&self, drag_id: &str, operation: DragOperation) {
        let mut cancelled = false;
        let mut finished = false;
        if let Ok(mut state) = self.state.lock() {
            if state.active_session.as_deref() == Some(drag_id) {
                state.active_session = None;
            }
            if let Some(drag) = state.drags.get_mut(drag_id) {
                drag.ended = true;
                if operation == DragOperation::None {
                    for promise in drag.promises.values_mut() {
                        if !promise.completion_sent {
                            let _ = promise
                                .completion_tx
                                .send(Err("drag was cancelled".to_owned()));
                            promise.completion_sent = true;
                        }
                    }
                    cancelled = true;
                } else {
                    finished = drag
                        .promises
                        .values()
                        .all(|promise| promise.handler_finished);
                }
            }
            if cancelled || finished {
                state.drags.remove(drag_id);
            }
        }
        if cancelled {
            let _ = self.event_tx.send(MacFileBridgeEvent::Cancelled {
                drag_id: drag_id.to_owned(),
            });
        }
        let _ = self.event_tx.send(MacFileBridgeEvent::Ended {
            drag_id: drag_id.to_owned(),
            operation,
        });
    }

    pub(super) fn abort_start(&self, drag_id: &str, error: String) {
        if let Ok(mut state) = self.state.lock() {
            if state.active_session.as_deref() == Some(drag_id) {
                state.active_session = None;
            }
            state.drags.remove(drag_id);
        }
        let _ = self.event_tx.send(MacFileBridgeEvent::Failed {
            drag_id: drag_id.to_owned(),
            promise_id: None,
            error,
        });
    }

    pub(super) fn fail_drag(&self, drag_id: &str, error: String) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "file bridge state is poisoned")?;
        let mut drag = state
            .drags
            .remove(drag_id)
            .ok_or_else(|| format!("unknown drag {drag_id}"))?;
        if state.active_session.as_deref() == Some(drag_id) {
            state.active_session = None;
        }
        for promise in drag.promises.values_mut() {
            if !promise.completion_sent {
                let _ = promise.completion_tx.send(Err(error.clone()));
                promise.completion_sent = true;
            }
        }
        drop(state);
        let _ = self.event_tx.send(MacFileBridgeEvent::Failed {
            drag_id: drag_id.to_owned(),
            promise_id: None,
            error,
        });
        Ok(())
    }

    pub(super) fn promise_failed(&self, drag_id: &str, promise_id: &str, error: String) {
        let _ = self.event_tx.send(MacFileBridgeEvent::Failed {
            drag_id: drag_id.to_owned(),
            promise_id: Some(promise_id.to_owned()),
            error,
        });
    }

    pub(super) fn contains_drag(&self, drag_id: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.drags.contains_key(drag_id))
    }

    pub(super) fn shutdown(&self, error: String) {
        let drag_ids = self
            .state
            .lock()
            .map(|state| state.drags.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for drag_id in drag_ids {
            let _ = self.fail_drag(&drag_id, error.clone());
        }
    }
}
