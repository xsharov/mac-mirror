use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use block2::DynBlock;
use crossbeam_channel::Receiver;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem,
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
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "MacMirrorDraggingSource"]
    #[thread_kind = MainThreadOnly]
    #[ivars = DragSourceIvars]
    struct DragSource;

    unsafe impl NSObjectProtocol for DragSource {}

    unsafe impl NSDraggingSource for DragSource {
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
        });
        unsafe { msg_send![super(this), init] }
    }
}

struct DragSourceWindow {
    window: Retained<NSWindow>,
    view: Retained<NSView>,
}

impl DragSourceWindow {
    fn new(mtm: MainThreadMarker, screen_point: NSPoint) -> Result<Self, String> {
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
        window.setIgnoresMouseEvents(true);
        window.setLevel(NSStatusWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        let view = window
            .contentView()
            .ok_or_else(|| "macOS drag source window has no content view".to_owned())?;
        Ok(Self { window, view })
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
    source_window: Option<DragSourceWindow>,
    _source: Retained<DragSource>,
    _providers: Vec<Retained<NSFilePromiseProvider>>,
    _delegates: Vec<Retained<PromiseDelegate>>,
    _items: Vec<Retained<NSDraggingItem>>,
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
    if !core.can_start(&offer.drag_id) {
        return Err("native drag was cancelled before initiation".to_owned());
    }
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return Err(
            "macOS cannot start a native drag because the primary mouse button is not pressed"
                .to_owned(),
        );
    }
    let screen_point = NSEvent::mouseLocation();
    let source_window = DragSourceWindow::new(mtm, screen_point)?;
    let window_point = source_window.window.convertPointFromScreen(screen_point);
    let view_point = source_window.view.convertPoint_fromView(window_point, None);
    let event = drag_event(&source_window.window, window_point)?;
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
    let view = source_window.view.clone();
    let window = source_window.window.clone();
    let item_array = NSArray::from_retained_slice(&items);
    let source_for_session = source.clone();
    if !core.can_start(&offer.drag_id) || NSEvent::pressedMouseButtons() & 1 == 0 {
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
                source_window: Some(source_window),
                _source: source,
                _providers: providers,
                _delegates: delegates,
                _items: items,
            },
        );
        removed
    });
    drop(stale);
    window.orderFrontRegardless();
    let source_object: &ProtocolObject<dyn NSDraggingSource> =
        ProtocolObject::from_ref(&*source_for_session);
    let session =
        view.beginDraggingSessionWithItems_event_source(&item_array, &event, source_object);
    session.setAnimatesToStartingPositionsOnCancelOrFail(false);
    NATIVE_DRAGS.with(|registry| {
        if let Some(drag) = registry
            .borrow_mut()
            .get_mut(&(bridge_id, offer.drag_id.clone()))
        {
            drag.session = Some(session);
        }
    });
    core.started(&offer.drag_id);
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

fn release_source_resources(bridge_id: u64, drag_id: &str) {
    let resources = NATIVE_DRAGS.with(|registry| {
        registry
            .borrow_mut()
            .get_mut(&(bridge_id, drag_id.to_owned()))
            .map(|drag| (drag.session.take(), drag.source_window.take()))
    });
    drop(resources);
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

fn drag_event(window: &NSWindow, window_point: NSPoint) -> Result<Retained<NSEvent>, String> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        NSEventType::LeftMouseDown,
        window_point,
        NSEvent::modifierFlags_class(),
        NSProcessInfo::processInfo().systemUptime(),
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
    .ok_or_else(|| "macOS refused to create a synthetic drag event".to_owned())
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
