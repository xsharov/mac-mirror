use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSColor, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEvent, NSFont, NSPasteboardWriting, NSTextField, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL,
};

pub(super) struct ShelfRowIvars {
    transfer_id: String,
    paths: RefCell<Vec<PathBuf>>,
    mouse_down: RefCell<Option<Retained<NSEvent>>>,
    dragging: Cell<bool>,
    status: Retained<NSTextField>,
}

thread_local! {
    static ACTIVE_ROWS: RefCell<HashMap<usize, Retained<ShelfRow>>> = RefCell::new(HashMap::new());
}

define_class!(
    #[unsafe(super(NSTextField))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ShelfRowIvars]
    pub(super) struct ShelfRow;

    unsafe impl NSObjectProtocol for ShelfRow {}

    impl ShelfRow {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            *self.ivars().mouse_down.borrow_mut() =
                (!self.ivars().paths.borrow().is_empty()).then(|| event.into());
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            self.ivars().mouse_down.borrow_mut().take();
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let Some(mouse_down) = self.ivars().mouse_down.borrow().clone() else {
                return;
            };
            let origin = mouse_down.locationInWindow();
            let point = event.locationInWindow();
            if self.ivars().dragging.get()
                || (point.x - origin.x).hypot(point.y - origin.y) < 4.0
            {
                return;
            }
            self.ivars().mouse_down.borrow_mut().take();
            self.start_drag(&mouse_down);
        }
    }

    unsafe impl NSDraggingSource for ShelfRow {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy
        }

        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifiers(&self, _session: &NSDraggingSession) -> bool {
            true
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn drag_ended(
            &self,
            _session: &NSDraggingSession,
            _point: NSPoint,
            operation: NSDragOperation,
        ) {
            let _keep_alive: Retained<Self> = self.into();
            self.ivars().dragging.set(false);
            let status = if operation.contains(NSDragOperation::Copy) {
                "Copied. You can drag these files again."
            } else {
                "Ready. Drag a file or drag all files to Finder or another app."
            };
            self.ivars().status.setStringValue(&NSString::from_str(status));
            crate::diagnostics::event(
                "mac.shelf_drag_ended",
                serde_json::json!({
                    "transfer_id": self.ivars().transfer_id,
                    "copied": operation.contains(NSDragOperation::Copy),
                }),
            );
            ACTIVE_ROWS.with(|rows| {
                rows.borrow_mut().remove(&(self as *const Self as usize));
            });
        }
    }
);

impl ShelfRow {
    pub(super) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        transfer_id: &str,
        title: &str,
        status: &NSTextField,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(ShelfRowIvars {
            transfer_id: transfer_id.to_owned(),
            paths: RefCell::new(Vec::new()),
            mouse_down: RefCell::new(None),
            dragging: Cell::new(false),
            status: status.into(),
        });
        let row: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        row.setStringValue(&NSString::from_str(title));
        row.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        row.setEditable(false);
        row.setSelectable(false);
        row.setBezeled(false);
        row.setBordered(false);
        row.setDrawsBackground(false);
        row.setMaximumNumberOfLines(1);
        row.setTextColor(Some(&NSColor::secondaryLabelColor()));
        row
    }

    pub(super) fn set_paths(&self, paths: Vec<PathBuf>) {
        *self.ivars().paths.borrow_mut() = paths;
        self.ivars().mouse_down.borrow_mut().take();
        self.setTextColor(Some(&NSColor::labelColor()));
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.ivars().dragging.get()
    }

    fn start_drag(&self, event: &NSEvent) {
        let paths = self.ivars().paths.borrow().clone();
        if paths.is_empty() {
            return;
        }
        if paths.iter().any(|path| {
            !path
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file() || metadata.is_dir())
        }) {
            self.ivars().status.setStringValue(&NSString::from_str(
                "Some received files are no longer available. Send them again.",
            ));
            return;
        }
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let workspace = NSWorkspace::sharedWorkspace();
        let mut items = Vec::with_capacity(paths.len());
        for (index, path) in paths.iter().enumerate() {
            let Some(url) = NSURL::from_file_path(path) else {
                self.ivars().status.setStringValue(&NSString::from_str(
                    "This file cannot be dragged. Open its transfer folder instead.",
                ));
                return;
            };
            let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*url);
            let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
            let icon = workspace.iconForFile(&NSString::from_str(&path.to_string_lossy()));
            icon.setSize(NSSize::new(32.0, 32.0));
            let offset = index.min(5) as f64 * 3.0;
            let frame = NSRect::new(
                NSPoint::new(point.x - 16.0 + offset, point.y - 16.0 - offset),
                NSSize::new(32.0, 32.0),
            );
            unsafe { item.setDraggingFrame_contents(frame, Some(icon.as_ref())) };
            items.push(item);
        }
        let source: &ProtocolObject<dyn NSDraggingSource> = ProtocolObject::from_ref(self);
        self.ivars().dragging.set(true);
        ACTIVE_ROWS.with(|rows| {
            rows.borrow_mut()
                .insert(self as *const Self as usize, self.into());
        });
        let item_array = NSArray::from_retained_slice(&items);
        let session: Option<Retained<NSDraggingSession>> = unsafe {
            msg_send![self, beginDraggingSessionWithItems: &*item_array, event: event, source: source]
        };
        let Some(session) = session else {
            self.ivars().dragging.set(false);
            ACTIVE_ROWS.with(|rows| {
                rows.borrow_mut().remove(&(self as *const Self as usize));
            });
            self.ivars().status.setStringValue(&NSString::from_str(
                "macOS could not start dragging. Release the mouse button and try again.",
            ));
            crate::diagnostics::event(
                "mac.shelf_drag_failed",
                serde_json::json!({ "transfer_id": self.ivars().transfer_id }),
            );
            return;
        };
        session.setAnimatesToStartingPositionsOnCancelOrFail(true);
        crate::diagnostics::event(
            "mac.shelf_drag_started",
            serde_json::json!({
                "transfer_id": self.ivars().transfer_id,
                "items": paths.len(),
            }),
        );
    }
}
