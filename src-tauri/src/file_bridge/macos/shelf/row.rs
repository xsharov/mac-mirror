use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBezierPath, NSColor, NSCursor, NSDragOperation, NSDraggingContext,
    NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent, NSFont, NSImage, NSImageScaling,
    NSImageView, NSLineBreakMode, NSPasteboardWriting, NSTextAlignment, NSTextField, NSView,
    NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL,
};

use super::{FileShelfItem, rect};

pub(super) enum RowKind<'a> {
    File(&'a FileShelfItem),
    Group(usize),
}

pub(super) struct ShelfRowIvars {
    label: Retained<NSTextField>,
    group: bool,
    transfer_id: String,
    paths: RefCell<Vec<PathBuf>>,
    mouse_down: RefCell<Option<Retained<NSEvent>>>,
    dragging: Cell<bool>,
    status: OnceCell<Retained<NSTextField>>,
}

thread_local! {
    static ACTIVE_ROWS: RefCell<HashMap<usize, Retained<ShelfRow>>> = RefCell::new(HashMap::new());
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ShelfRowIvars]
    pub(super) struct ShelfRow;

    unsafe impl NSObjectProtocol for ShelfRow {}

    impl ShelfRow {
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<Retained<NSView>> {
            let hit: Option<Retained<NSView>> = unsafe { msg_send![super(self), hitTest: point] };
            hit.map(|_| Retained::from(&**self))
        }

        #[unsafe(method(mouseDownCanMoveWindow))]
        fn can_move_window(&self) -> bool {
            false
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursors(&self) {
            if !self.ivars().paths.borrow().is_empty() {
                self.addCursorRect_cursor(self.visibleRect(), &NSCursor::openHandCursor());
            }
        }

        #[unsafe(method(drawRect:))]
        fn draw_row(&self, _dirty: NSRect) {
            let bounds = self.bounds();
            let width = bounds.size.width;
            let height = bounds.size.height;
            let tile = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                rect(0.5, 0.5, width - 1.0, height - 1.0), 14.0, 14.0,
            );
            let (tint, opacity) = if self.ivars().group {
                (NSColor::controlAccentColor(), 0.13)
            } else {
                (NSColor::labelColor(), 0.055)
            };
            tint.colorWithAlphaComponent(opacity).setFill();
            tile.fill();
            tint.colorWithAlphaComponent(opacity * 2.0).setStroke();
            tile.setLineWidth(1.0);
            tile.stroke();

            if !self.ivars().paths.borrow().is_empty() {
                NSColor::secondaryLabelColor().setFill();
                for x in [width - 24.0, width - 19.0] {
                    for y in [-5.0, 0.0, 5.0] {
                        NSBezierPath::bezierPathWithOvalInRect(
                            rect(x - 1.25, height / 2.0 + y - 1.25, 2.5, 2.5),
                        ).fill();
                    }
                }
            }
        }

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
            let status = if operation.contains(NSDragOperation::Copy) { "Copied" } else { "Ready" };
            self.set_status(status, &NSColor::systemGreenColor(), None);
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
        kind: RowKind<'_>,
    ) -> Retained<Self> {
        let group = matches!(kind, RowKind::Group(_));
        let width = frame.size.width;
        let mid = frame.size.height / 2.0;
        let title = match kind {
            RowKind::File(file) => NSString::from_str(&file.display_name),
            RowKind::Group(count) => NSString::from_str(&format!("Drag all · {count}")),
        };
        let label = NSTextField::labelWithString(&title, mtm);
        label.setFrame(rect(52.0, mid - 9.0, width - 94.0, 18.0));
        label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        label.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        label.setMaximumNumberOfLines(1);
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        let this = mtm.alloc::<Self>().set_ivars(ShelfRowIvars {
            label,
            group,
            transfer_id: transfer_id.to_owned(),
            paths: RefCell::new(Vec::new()),
            mouse_down: RefCell::new(None),
            dragging: Cell::new(false),
            status: OnceCell::new(),
        });
        let row: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        row.setToolTip(Some(&title));
        row.addSubview(&row.ivars().label);
        let (symbol, tint) = file_symbol(kind);
        let icon =
            NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(14.0, mid - 12.0, 24.0, 24.0));
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            None,
        );
        icon.setImage(image.as_deref());
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        icon.setContentTintColor(Some(&tint));
        row.addSubview(&icon);
        row
    }

    pub(super) fn set_status(&self, text: &str, color: &NSColor, detail: Option<&str>) {
        let status = self.ivars().status.get_or_init(|| {
            let bounds = self.bounds();
            let width = bounds.size.width;
            let mid = bounds.size.height / 2.0;
            let label = &self.ivars().label;
            label.setFrameSize(NSSize::new(width - 172.0, 18.0));
            let status = NSTextField::labelWithString(&NSString::new(), self.mtm());
            status.setFrame(rect(width - 116.0, mid - 8.0, 76.0, 16.0));
            status.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            status.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            status.setAlignment(NSTextAlignment::Right);
            self.addSubview(&status);
            status
        });
        status.setStringValue(&NSString::from_str(text));
        status.setTextColor(Some(color));
        let title = self.ivars().label.stringValue();
        let tip = match detail {
            Some(detail) => NSString::from_str(&format!("{title}\n{detail}")),
            None => title,
        };
        self.setToolTip(Some(&tip));
    }

    pub(super) fn set_paths(&self, paths: Vec<PathBuf>) {
        *self.ivars().paths.borrow_mut() = paths;
        self.ivars().mouse_down.borrow_mut().take();
        self.ivars()
            .label
            .setTextColor(Some(&NSColor::labelColor()));
        self.setNeedsDisplay(true);
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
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
            self.set_status(
                "File missing",
                &NSColor::systemRedColor(),
                Some("Some received files are no longer available. Send them again."),
            );
            return;
        }
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let workspace = NSWorkspace::sharedWorkspace();
        let mut items = Vec::with_capacity(paths.len());
        for (index, path) in paths.iter().enumerate() {
            let Some(url) = NSURL::from_file_path(path) else {
                self.set_status(
                    "Can't drag",
                    &NSColor::systemRedColor(),
                    Some("This file cannot be dragged. Open its transfer folder instead."),
                );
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
            self.set_status(
                "Try again",
                &NSColor::systemRedColor(),
                Some("macOS could not start dragging. Release the mouse button and try again."),
            );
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

fn file_symbol(kind: RowKind<'_>) -> (&'static str, Retained<NSColor>) {
    let RowKind::File(file) = kind else {
        return ("square.stack.3d.up.fill", NSColor::controlAccentColor());
    };
    if file.is_directory {
        return ("folder.fill", NSColor::systemBlueColor());
    }
    let extension = std::path::Path::new(&file.display_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "heic" | "gif" | "webp" | "svg" | "tiff" => {
            ("photo", NSColor::systemBlueColor())
        }
        "mov" | "mp4" | "mkv" | "avi" | "webm" => ("film", NSColor::systemPurpleColor()),
        "mp3" | "wav" | "flac" | "m4a" | "aac" => ("waveform", NSColor::systemPinkColor()),
        "zip" | "7z" | "rar" | "gz" | "tar" => ("archivebox.fill", NSColor::systemOrangeColor()),
        "pdf" => ("doc.richtext", NSColor::systemRedColor()),
        _ => ("doc.fill", NSColor::controlAccentColor()),
    }
}
