use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::DynBlock;
use core_graphics::event::CGEvent;
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use crossbeam_channel::Receiver;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSEvent, NSEventType, NSFilePromiseProvider,
    NSFilePromiseProviderDelegate, NSPasteboardWriting, NSStatusWindowLevel, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSDictionary, NSError, NSLocalizedDescriptionKey, NSObject,
    NSObjectProtocol, NSOperationQueue, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, NSURL,
};

use super::state::{BridgeCore, PreparedPromise};
use super::{DragItem, DragOffer, DragOperation, PromiseDestination};

struct PromiseDelegateIvars {
    core: Arc<BridgeCore>,
    drag_id: String,
    item: DragItem,
    completion_rx: Receiver<Result<(), String>>,
    operation_queue: Retained<NSOperationQueue>,
    invoked: AtomicBool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "MacMirrorFilePromiseDelegate"]
    #[ivars = PromiseDelegateIvars]
    struct PromiseDelegate;

    unsafe impl NSObjectProtocol for PromiseDelegate {}

    unsafe impl NSFilePromiseProviderDelegate for PromiseDelegate {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn file_name(
            &self,
            _provider: &NSFilePromiseProvider,
            _file_type: &NSString,
        ) -> Retained<NSString> {
            NSString::from_str(&self.ivars().item.display_name)
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write_promise(
            &self,
            _provider: &NSFilePromiseProvider,
            destination_url: &NSURL,
            completion_handler: &DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let ivars = self.ivars();
            let requested_at = std::time::Instant::now();
            crate::diagnostics::event(
                "mac.drag_promise_requested",
                serde_json::json!({
                    "drag_id": ivars.drag_id,
                    "promise_id": ivars.item.promise_id,
                }),
            );
            let result = if ivars.invoked.swap(true, Ordering::AcqRel) {
                Err(format!(
                    "promise {} was requested twice",
                    ivars.item.promise_id
                ))
            } else {
                promise_destination(destination_url, &ivars.item).and_then(|destination| {
                    ivars
                        .core
                        .register_destination(&ivars.drag_id, destination)?;
                    ivars
                        .completion_rx
                        .recv()
                        .map_err(|_| "file transfer completion channel closed".to_owned())?
                })
            };
            crate::diagnostics::event(
                "mac.drag_promise_completed",
                serde_json::json!({
                    "drag_id": ivars.drag_id,
                    "promise_id": ivars.item.promise_id,
                    "succeeded": result.is_ok(),
                    "elapsed_ms": requested_at.elapsed().as_millis(),
                }),
            );
            match result {
                Ok(()) => completion_handler.call((std::ptr::null_mut(),)),
                Err(error) => {
                    ivars.core.promise_failed(
                        &ivars.drag_id,
                        &ivars.item.promise_id,
                        error.clone(),
                    );
                    let error = promise_error(&error);
                    completion_handler.call((Retained::as_ptr(&error) as *mut NSError,));
                }
            }
            ivars
                .core
                .handler_finished(&ivars.drag_id, &ivars.item.promise_id);
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn operation_queue(&self, _provider: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            self.ivars().operation_queue.clone()
        }
    }
);

impl PromiseDelegate {
    fn new(core: Arc<BridgeCore>, drag_id: String, prepared: PreparedPromise) -> Retained<Self> {
        let operation_queue = NSOperationQueue::new();
        operation_queue.setMaxConcurrentOperationCount(1);
        operation_queue.setName(Some(&NSString::from_str("Mac Mirror file promise")));
        let this = Self::alloc().set_ivars(PromiseDelegateIvars {
            core,
            drag_id,
            item: prepared.item,
            completion_rx: prepared.completion_rx,
            operation_queue,
            invoked: AtomicBool::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }
}

struct DragSourceIvars {
    bridge_id: u64,
    core: Arc<BridgeCore>,
    drag_id: String,
    moves: Cell<u64>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "MacMirrorDraggingSource"]
    #[thread_kind = MainThreadOnly]
    #[ivars = DragSourceIvars]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
        #[unsafe(method(draggingSession:willBeginAtPoint:))]
        fn began(&self, _session: &NSDraggingSession, _screen_point: NSPoint) {
            let ivars = self.ivars();
            trace_drag(
                "mac.drag_will_begin",
                &ivars.core,
                &ivars.drag_id,
                serde_json::json!({
                    "button_mask": NSEvent::pressedMouseButtons(),
                    "event_number": crate::engine::remote_primary_mouse_event_number(),
                }),
            );
            log::info!("macOS native drag {} started", ivars.drag_id);
            ivars.core.started(&ivars.drag_id);
            hide_source_window(ivars.bridge_id, &ivars.drag_id);
        }

        #[unsafe(method(draggingSession:movedToPoint:))]
        fn moved(&self, _session: &NSDraggingSession, _screen_point: NSPoint) {
            let ivars = self.ivars();
            let moves = ivars.moves.get() + 1;
            ivars.moves.set(moves);
            if moves == 1 || moves.is_multiple_of(128) {
                crate::diagnostics::event(
                    "mac.drag_did_move",
                    serde_json::json!({
                        "drag_id": ivars.drag_id,
                        "moves": moves,
                    }),
                );
            }
        }

        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(
            &self,
            _session: &NSDraggingSession,
            _screen_point: NSPoint,
            operation: NSDragOperation,
        ) {
            let ivars = self.ivars();
            crate::diagnostics::event(
                "mac.drag_did_end",
                serde_json::json!({
                    "drag_id": ivars.drag_id,
                    "operation": operation.0,
                    "moves": ivars.moves.get(),
                }),
            );
            log::info!(
                "macOS native drag {} ended with {operation:?}",
                ivars.drag_id
            );
            ivars.core.ended(&ivars.drag_id, drag_operation(operation));
            release_source_resources(ivars.bridge_id, &ivars.drag_id);
        }
    }
);

impl DragSource {
    fn new(
        mtm: MainThreadMarker,
        bridge_id: u64,
        core: Arc<BridgeCore>,
        drag_id: String,
    ) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(DragSourceIvars {
            bridge_id,
            core,
            drag_id,
            moves: Cell::new(0),
        });
        unsafe { msg_send![super(this), init] }
    }
}

struct DragSourceViewIvars {
    bridge_id: u64,
    core: Arc<BridgeCore>,
    drag_id: String,
    event_number: i64,
}

define_class!(
    #[unsafe(super(NSView))]
    #[name = "MacMirrorDragSourceView"]
    #[thread_kind = MainThreadOnly]
    #[ivars = DragSourceViewIvars]
    struct DragSourceView;

    unsafe impl NSObjectProtocol for DragSourceView {}

    impl DragSourceView {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(shouldDelayWindowOrderingForEvent:))]
        fn delays_window_ordering(&self, _event: &NSEvent) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let ivars = self.ivars();
            let current_number = crate::engine::remote_primary_mouse_event_number();
            trace_drag("mac.drag_mouse_down", &ivars.core, &ivars.drag_id, serde_json::json!({
                "event_number": event.eventNumber(),
                "expected_number": ivars.event_number,
                "current_number": current_number,
                "window_number": event.windowNumber(),
                "button_mask": NSEvent::pressedMouseButtons(),
            }));
            NSApplication::sharedApplication(self.mtm()).preventWindowOrdering();
            if !ivars.core.can_start(&ivars.drag_id) {
                return;
            }
            if current_number != ivars.event_number || event.eventNumber() as i64 != current_number {
                ivars.core.abort_start(&ivars.drag_id, "native drag was released before source dispatch".to_owned());
                discard_drag(ivars.bridge_id, &ivars.drag_id);
                return;
            }
            let core = Arc::clone(&ivars.core);
            let drag_id = ivars.drag_id.clone();
            let bridge_id = ivars.bridge_id;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                objc2::exception::catch(std::panic::AssertUnwindSafe(|| {
                    start_session(event, bridge_id, &drag_id);
                }))
            }));
            let error = match result {
                Ok(Ok(())) => return,
                Ok(Err(error)) => format!("macOS rejected native drag initiation: {error:?}"),
                Err(_) => "macOS native drag initiation panicked".to_owned(),
            };
            discard_drag(bridge_id, &drag_id);
            core.abort_start(&drag_id, error);
        }
    }
);

struct DragSourceWindow {
    window: Retained<NSWindow>,
    view: Retained<DragSourceView>,
}

impl DragSourceWindow {
    fn new(
        mtm: MainThreadMarker,
        screen_point: NSPoint,
        bridge_id: u64,
        core: Arc<BridgeCore>,
        drag_id: String,
        event_number: i64,
    ) -> Self {
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                source_window_frame(screen_point),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        let clear = NSColor::clearColor();
        window.setBackgroundColor(Some(&clear));
        window.setOpaque(false);
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(false);
        window.setLevel(NSStatusWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        let view = mtm
            .alloc::<DragSourceView>()
            .set_ivars(DragSourceViewIvars {
                bridge_id,
                core,
                drag_id,
                event_number,
            });
        let view: Retained<DragSourceView> = unsafe {
            msg_send![super(view), initWithFrame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(96.0, 96.0))]
        };
        window.setContentView(Some(&view));
        Self { window, view }
    }
}

impl Drop for DragSourceWindow {
    fn drop(&mut self) {
        self.window.orderOut(None);
        self.window.close();
    }
}

struct NativeDrag {
    session: Option<Retained<NSDraggingSession>>,
    ended: bool,
    source_window: Option<DragSourceWindow>,
    source: Retained<DragSource>,
    _providers: Vec<Retained<NSFilePromiseProvider>>,
    _delegates: Vec<Retained<PromiseDelegate>>,
    items: Vec<Retained<NSDraggingItem>>,
}

thread_local! {
    static NATIVE_DRAGS: RefCell<HashMap<(u64, String), NativeDrag>> = RefCell::new(HashMap::new());
}

#[allow(deprecated)]
pub(super) fn begin_drag(
    mtm: MainThreadMarker,
    bridge_id: u64,
    core: Arc<BridgeCore>,
    offer: DragOffer,
    prepared: Vec<PreparedPromise>,
) -> Result<(), String> {
    trace_drag(
        "mac.drag_main_thread",
        &core,
        &offer.drag_id,
        serde_json::json!({
            "button_mask": NSEvent::pressedMouseButtons(),
            "event_number": crate::engine::remote_primary_mouse_event_number(),
        }),
    );
    if !core.can_start(&offer.drag_id) {
        return Err("native drag was cancelled before initiation".to_owned());
    }
    let previous_session = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow()
            .iter()
            .any(|((id, _), drag)| *id == bridge_id && drag.session.is_some())
    });
    if previous_session {
        return Err("the previous macOS drag session is still ending".to_owned());
    }
    let event_number = crate::engine::remote_primary_mouse_event_number();
    if event_number == 0 || NSEvent::pressedMouseButtons() & 1 == 0 {
        return Err(
            "macOS cannot start a native drag because the primary mouse button is not pressed"
                .to_owned(),
        );
    }
    let screen_point = NSEvent::mouseLocation();
    let source_window = DragSourceWindow::new(
        mtm,
        screen_point,
        bridge_id,
        Arc::clone(&core),
        offer.drag_id.clone(),
        event_number,
    );
    let window_point = source_window.window.convertPointFromScreen(screen_point);
    let view_point = source_window.view.convertPoint_fromView(window_point, None);
    let source = DragSource::new(mtm, bridge_id, Arc::clone(&core), offer.drag_id.clone());
    let workspace = NSWorkspace::sharedWorkspace();
    let mut providers = Vec::with_capacity(prepared.len());
    let mut delegates = Vec::with_capacity(prepared.len());
    let mut items = Vec::with_capacity(prepared.len());
    for (index, promise) in prepared.into_iter().enumerate() {
        let file_type = NSString::from_str(&promise.item.content_type);
        let icon_type = NSString::from_str(drag_icon_type(&promise.item));
        let delegate = PromiseDelegate::new(Arc::clone(&core), offer.drag_id.clone(), promise);
        let delegate_object: &ProtocolObject<dyn NSFilePromiseProviderDelegate> =
            ProtocolObject::from_ref(&*delegate);
        let provider = NSFilePromiseProvider::initWithFileType_delegate(
            NSFilePromiseProvider::alloc(),
            &file_type,
            delegate_object,
        );
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*provider);
        let dragging_item =
            NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
        let icon = workspace.iconForFileType(&icon_type);
        let size = NSSize::new(48.0, 48.0);
        icon.setSize(size);
        let frame = drag_item_frame(view_point, index);
        unsafe { dragging_item.setDraggingFrame_contents(frame, Some(icon.as_ref())) };
        providers.push(provider);
        delegates.push(delegate);
        items.push(dragging_item);
    }
    let window = source_window.window.clone();
    if !core.can_start(&offer.drag_id)
        || crate::engine::remote_primary_mouse_event_number() != event_number
        || NSEvent::pressedMouseButtons() & 1 == 0
    {
        return Err("native drag was cancelled before initiation".to_owned());
    }
    let stale = NATIVE_DRAGS.with(|registry| {
        let mut registry = registry.borrow_mut();
        let stale = registry
            .keys()
            .filter(|(id, drag_id)| *id == bridge_id && !core.contains_drag(drag_id))
            .cloned()
            .collect::<Vec<_>>();
        let removed = stale
            .into_iter()
            .filter_map(|key| registry.remove(&key))
            .collect::<Vec<_>>();
        registry.insert(
            (bridge_id, offer.drag_id.clone()),
            NativeDrag {
                session: None,
                ended: false,
                source_window: Some(source_window),
                source,
                _providers: providers,
                _delegates: delegates,
                items,
            },
        );
        removed
    });
    drop(stale);
    window.setFrameOrigin(source_window_frame(NSEvent::mouseLocation()).origin);
    window.orderFrontRegardless();
    trace_drag(
        "mac.drag_source_window_created",
        &core,
        &offer.drag_id,
        serde_json::json!({
            "window_number": window.windowNumber(),
            "hit_window_number": NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(NSEvent::mouseLocation(), 0, mtm),
            "event_number": event_number,
        }),
    );
    post_source_mouse_down(&window, event_number)?;
    trace_drag(
        "mac.drag_source_down",
        &core,
        &offer.drag_id,
        serde_json::json!({
            "window_number": window.windowNumber(),
            "event_number": event_number,
        }),
    );
    Ok(())
}

fn start_session(event: &NSEvent, bridge_id: u64, drag_id: &str) {
    let resources = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow()
            .get(&(bridge_id, drag_id.to_owned()))
            .filter(|drag| drag.session.is_none())
            .and_then(|drag| {
                let source_window = drag.source_window.as_ref()?;
                Some((
                    NSArray::from_retained_slice(&drag.items),
                    drag.source.clone(),
                    source_window.view.clone(),
                    source_window.window.clone(),
                ))
            })
    });
    let Some((item_array, source, view, _window)) = resources else {
        return;
    };
    let source_object: &ProtocolObject<dyn NSDraggingSource> = ProtocolObject::from_ref(&*source);
    let session: Option<Retained<NSDraggingSession>> = unsafe {
        msg_send![&*view, beginDraggingSessionWithItems: &*item_array, event: event, source: source_object]
    };
    let Some(session) = session else {
        let core = Arc::clone(&view.ivars().core);
        discard_drag(bridge_id, drag_id);
        core.abort_start(
            drag_id,
            "macOS refused to create the native drag session".to_owned(),
        );
        return;
    };
    session.setAnimatesToStartingPositionsOnCancelOrFail(false);
    trace_drag(
        "mac.drag_session_returned",
        &view.ivars().core,
        drag_id,
        serde_json::json!({}),
    );
    NATIVE_DRAGS.with(|registry| {
        if let Some(drag) = registry
            .borrow_mut()
            .get_mut(&(bridge_id, drag_id.to_owned()))
            && !drag.ended
        {
            drag.session = Some(session);
        }
    });
}

fn post_source_mouse_down(window: &NSWindow, number: i64) -> Result<(), String> {
    if number == 0 || crate::engine::remote_primary_mouse_event_number() != number {
        return Err("native drag was released before initiation".to_owned());
    }
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown,
        window.convertPointFromScreen(NSEvent::mouseLocation()),
        NSEvent::modifierFlags_class(),
        NSProcessInfo::processInfo().systemUptime(),
        window.windowNumber(),
        None,
        number as isize,
        1,
        1.0,
    )
    .ok_or_else(|| "could not create native drag source event".to_owned())?;
    NSApplication::sharedApplication(window.mtm()).postEvent_atStart(&event, true);
    Ok(())
}

pub(super) fn discard_drag(bridge_id: u64, drag_id: &str) {
    let drag = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow_mut()
            .remove(&(bridge_id, drag_id.to_owned()))
    });
    drop(drag);
}

pub(super) fn cancel_drag(bridge_id: u64, drag_id: &str) {
    let active = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow()
            .get(&(bridge_id, drag_id.to_owned()))
            .is_some_and(|drag| drag.session.is_some())
    });
    crate::diagnostics::event(
        "mac.drag_cancel",
        serde_json::json!({
            "drag_id": drag_id,
            "session_active": active,
        }),
    );
    if !active {
        discard_drag(bridge_id, drag_id);
        return;
    }
    let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else {
        return;
    };
    for pressed in [true, false] {
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 53, pressed) {
            event.post_to_pid(std::process::id() as i32);
        }
    }
}

pub(super) fn cancel_all(bridge_id: u64) {
    let drag_ids = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow()
            .keys()
            .filter(|(id, _)| *id == bridge_id)
            .map(|(_, drag_id)| drag_id.clone())
            .collect::<Vec<_>>()
    });
    for drag_id in drag_ids {
        cancel_drag(bridge_id, &drag_id);
    }
}

fn release_source_resources(bridge_id: u64, drag_id: &str) {
    let resources = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow_mut()
            .get_mut(&(bridge_id, drag_id.to_owned()))
            .map(|drag| {
                drag.ended = true;
                (drag.session.take(), drag.source_window.take())
            })
    });
    drop(resources);
}

fn hide_source_window(bridge_id: u64, drag_id: &str) {
    let window = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow()
            .get(&(bridge_id, drag_id.to_owned()))
            .and_then(|drag| drag.source_window.as_ref())
            .map(|source| source.window.clone())
    });
    if let Some(window) = window {
        window.setIgnoresMouseEvents(true);
        window.orderOut(None);
    }
}

fn trace_drag(
    stage: &'static str,
    core: &BridgeCore,
    drag_id: &str,
    mut fields: serde_json::Value,
) {
    core.note_start_stage(drag_id, stage);
    fields["drag_id"] = serde_json::json!(drag_id);
    crate::diagnostics::event(stage, fields);
}

fn source_window_frame(screen_point: NSPoint) -> NSRect {
    let size = NSSize::new(96.0, 96.0);
    NSRect::new(
        NSPoint::new(
            screen_point.x - size.width / 2.0,
            screen_point.y - size.height / 2.0,
        ),
        size,
    )
}

fn drag_item_frame(view_point: NSPoint, index: usize) -> NSRect {
    let size = NSSize::new(48.0, 48.0);
    let offset = (index.min(5) as f64) * 3.0;
    NSRect::new(
        NSPoint::new(view_point.x - 16.0 + offset, view_point.y - 16.0 - offset),
        size,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_window_is_centered_on_cursor() {
        let frame = source_window_frame(NSPoint::new(120.0, 80.0));
        assert_eq!(frame.origin.x, 72.0);
        assert_eq!(frame.origin.y, 32.0);
        assert_eq!(frame.size.width, 96.0);
        assert_eq!(frame.size.height, 96.0);
    }

    #[test]
    fn drag_item_cascade_is_bounded() {
        let cursor = NSPoint::new(48.0, 48.0);
        let first = drag_item_frame(cursor, 0);
        let sixth = drag_item_frame(cursor, 5);
        let later = drag_item_frame(cursor, 20);
        assert_eq!(first.origin.x, 32.0);
        assert_eq!(first.origin.y, 32.0);
        assert_eq!(sixth.origin.x, 47.0);
        assert_eq!(sixth.origin.y, 17.0);
        assert_eq!(later, sixth);
    }

    #[test]
    fn promised_file_uses_finders_full_destination_without_wrapper_directory() {
        let item = drag_item("report.txt", false);
        let url = NSURL::fileURLWithPath(&NSString::from_str("/tmp/Desktop/report.txt"));
        let destination = promise_destination(&url, &item).unwrap();
        assert_eq!(
            destination.destination_path,
            std::path::Path::new("/tmp/Desktop/report.txt")
        );
        assert_eq!(destination.promise_id, item.promise_id);
    }

    #[test]
    fn promised_directory_uses_finders_destination_without_duplicate_name() {
        let item = drag_item("Photos", true);
        let url =
            NSURL::fileURLWithPath_isDirectory(&NSString::from_str("/tmp/Desktop/Photos"), true);
        let destination = promise_destination(&url, &item).unwrap();
        assert_eq!(
            destination.destination_path,
            std::path::Path::new("/tmp/Desktop/Photos")
        );
    }

    #[test]
    fn promised_destination_preserves_name_selected_by_finder() {
        let item = drag_item("report.txt", false);
        let url = NSURL::fileURLWithPath(&NSString::from_str("/tmp/Desktop/report 2.txt"));
        let destination = promise_destination(&url, &item).unwrap();
        assert_eq!(
            destination.destination_path,
            std::path::Path::new("/tmp/Desktop/report 2.txt")
        );
    }

    fn drag_item(name: &str, is_directory: bool) -> DragItem {
        DragItem {
            promise_id: "drag:0".to_owned(),
            display_name: name.to_owned(),
            content_type: if is_directory {
                "public.folder"
            } else {
                "public.data"
            }
            .to_owned(),
            is_directory,
        }
    }
}

fn promise_destination(
    destination_url: &NSURL,
    item: &DragItem,
) -> Result<PromiseDestination, String> {
    if !destination_url.isFileURL() {
        return Err("Finder supplied a non-file destination URL".to_owned());
    }
    let destination_path = destination_url
        .path()
        .map(|path| path.to_string().into())
        .ok_or_else(|| "Finder destination URL has no filesystem path".to_owned())?;
    let destination_url_string = destination_url
        .absoluteString()
        .map(|url| url.to_string())
        .ok_or_else(|| "Finder destination URL has no absolute representation".to_owned())?;
    Ok(PromiseDestination {
        promise_id: item.promise_id.clone(),
        destination_url: destination_url_string,
        destination_path,
    })
}

fn drag_icon_type(item: &DragItem) -> &str {
    if item.is_directory {
        &item.content_type
    } else {
        std::path::Path::new(&item.display_name)
            .extension()
            .and_then(|extension| extension.to_str())
            .filter(|extension| !extension.is_empty())
            .unwrap_or(&item.content_type)
    }
}

fn promise_error(message: &str) -> Retained<NSError> {
    let domain = NSString::from_str("com.mac-mirror.file-promise");
    let description = NSString::from_str(message);
    let value: &AnyObject = description.as_ref();
    let user_info = NSDictionary::from_slices(&[unsafe { NSLocalizedDescriptionKey }], &[value]);
    unsafe { NSError::errorWithDomain_code_userInfo(&domain, 1, Some(&user_info)) }
}

fn drag_operation(operation: NSDragOperation) -> DragOperation {
    if operation == NSDragOperation::None {
        DragOperation::None
    } else if operation.contains(NSDragOperation::Copy) {
        DragOperation::Copy
    } else if operation.contains(NSDragOperation::Move) {
        DragOperation::Move
    } else if operation.contains(NSDragOperation::Link) {
        DragOperation::Link
    } else {
        DragOperation::Other
    }
}
