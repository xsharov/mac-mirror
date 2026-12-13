mod row;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSScrollView,
    NSTitlebarSeparatorStyle, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::file_bridge::FileShelfItem;
use row::{RowKind, ShelfRow};

const HEADER: f64 = 42.0;
const INSET: f64 = 14.0;
const ROW_HEIGHT: f64 = 54.0;
const GAP: f64 = 6.0;
const STRIDE: f64 = ROW_HEIGHT + GAP;
const VISIBLE_ROWS: usize = 6;

type ShelfKey = (u64, String);

struct ShelfWindow {
    window: Retained<NSWindow>,
    primary: Retained<ShelfRow>,
    rows: Vec<Retained<ShelfRow>>,
    _delegate: Retained<ShelfDelegate>,
}

thread_local! {
    static SHELVES: RefCell<HashMap<ShelfKey, ShelfWindow>> = RefCell::new(HashMap::new());
}

struct ShelfDelegateIvars {
    key: ShelfKey,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ShelfDelegateIvars]
    struct ShelfDelegate;

    unsafe impl NSObjectProtocol for ShelfDelegate {}

    unsafe impl NSWindowDelegate for ShelfDelegate {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _sender: &NSWindow) -> bool {
            SHELVES.with(|registry| {
                registry
                    .borrow()
                    .get(&self.ivars().key)
                    .is_none_or(|shelf| {
                        !shelf.primary.is_dragging()
                            && !shelf.rows.iter().any(|row| row.is_dragging())
                    })
            })
        }

        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _notification: &NSNotification) {
            let _keep_alive: Retained<Self> = self.into();
            let closed = SHELVES.with(|registry| registry.borrow_mut().remove(&self.ivars().key));
            if let Some(shelf) = closed {
                shelf.window.setDelegate(None);
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct ShelfDocument;

    unsafe impl NSObjectProtocol for ShelfDocument {}

    impl ShelfDocument {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

pub(super) fn show(
    mtm: MainThreadMarker,
    bridge_id: u64,
    transfer_id: String,
    items: Vec<FileShelfItem>,
) {
    let key = (bridge_id, transfer_id.clone());
    let existing = SHELVES.with(|registry| {
        registry
            .borrow()
            .get(&key)
            .map(|shelf| shelf.window.clone())
    });
    if let Some(window) = existing {
        window.makeKeyAndOrderFront(None);
        return;
    }
    let width = 468.0;
    let grouped = items.len() > 1;
    let list_top = HEADER + if grouped { STRIDE } else { 0.0 };
    let list_height = rows_height(items.len().min(VISIBLE_ROWS));
    let height = list_top + list_height + INSET;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect(0.0, 0.0, width, height),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::FullSizeContentView,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Drag & drop from Windows"));
    window.setTitlebarAppearsTransparent(true);
    window.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);
    window.setContentMinSize(NSSize::new(380.0, list_top + ROW_HEIGHT + INSET));
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));

    let content = NSVisualEffectView::initWithFrame(
        NSVisualEffectView::alloc(mtm),
        rect(0.0, 0.0, width, height),
    );
    content.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    content.setMaterial(NSVisualEffectMaterial::Popover);
    content.setState(NSVisualEffectState::Active);
    let list_width = width - 2.0 * INSET;
    let all = grouped.then(|| {
        let row = ShelfRow::new(
            mtm,
            rect(INSET, height - HEADER - ROW_HEIGHT, list_width, ROW_HEIGHT),
            &transfer_id,
            RowKind::Group(items.len()),
        );
        row.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        content.addSubview(&row);
        row
    });
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        rect(INSET, INSET, list_width, list_height),
    );
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(false);
    scroll.setAutohidesScrollers(true);
    scroll.setDrawsBackground(false);
    let document = mtm.alloc::<ShelfDocument>().set_ivars(());
    let document_height = rows_height(items.len());
    let document: Retained<ShelfDocument> = unsafe {
        msg_send![super(document), initWithFrame: rect(0.0, 0.0, list_width, document_height)]
    };
    document.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    scroll.setDocumentView(Some(&document));
    let row_width = scroll.contentSize().width;
    document.setFrameSize(NSSize::new(row_width, document_height));
    let mut rows = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let row = ShelfRow::new(
            mtm,
            rect(0.0, index as f64 * STRIDE, row_width, ROW_HEIGHT),
            &transfer_id,
            RowKind::File(item),
        );
        row.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        document.addSubview(&row);
        rows.push(row);
    }
    let Some(primary) = all.or_else(|| rows.first().cloned()) else {
        return;
    };
    primary.set_status("Receiving…", &NSColor::secondaryLabelColor(), None);
    content.addSubview(&scroll);
    window.setContentView(Some(&content));
    let delegate = mtm
        .alloc::<ShelfDelegate>()
        .set_ivars(ShelfDelegateIvars { key: key.clone() });
    let delegate: Retained<ShelfDelegate> = unsafe { msg_send![super(delegate), init] };
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    SHELVES.with(|registry| {
        registry.borrow_mut().insert(
            key,
            ShelfWindow {
                window: window.clone(),
                primary,
                rows,
                _delegate: delegate,
            },
        );
    });
    window.center();
    window.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    crate::diagnostics::event(
        "mac.shelf_opened",
        serde_json::json!({
            "transfer_id": transfer_id, "items": items.len(),
        }),
    );
}

pub(super) fn update(bridge_id: u64, transfer_id: &str, completed: u64, total: u64) {
    with_shelf(bridge_id, transfer_id, |shelf| {
        if total > 0 {
            let percent = (completed.min(total) as f64 / total as f64 * 100.0) as u64;
            let detail = format!(
                "{:.1} / {:.1} MB",
                completed as f64 / 1e6,
                total as f64 / 1e6
            );
            shelf.primary.set_status(
                &format!("{percent}%"),
                &NSColor::secondaryLabelColor(),
                Some(&detail),
            );
        }
    });
}

pub(super) fn complete(bridge_id: u64, transfer_id: &str, paths: Vec<PathBuf>) {
    with_shelf(bridge_id, transfer_id, |shelf| {
        if paths.len() != shelf.rows.len() {
            shelf.primary.set_status(
                "Incomplete",
                &NSColor::systemRedColor(),
                Some("See Transfers for details."),
            );
            return;
        }
        for (row, path) in shelf.rows.iter().zip(&paths) {
            row.set_paths(vec![path.clone()]);
        }
        if paths.len() > 1 {
            shelf.primary.set_paths(paths);
        }
        shelf
            .primary
            .set_status("Ready", &NSColor::systemGreenColor(), None);
        crate::diagnostics::event(
            "mac.shelf_ready",
            serde_json::json!({
                "transfer_id": transfer_id, "items": shelf.rows.len(),
            }),
        );
    });
}

pub(super) fn fail(bridge_id: u64, transfer_id: &str, error: &str) {
    with_shelf(bridge_id, transfer_id, |shelf| {
        shelf
            .primary
            .set_status("Failed", &NSColor::systemRedColor(), Some(error));
    });
}

pub(super) fn close_all(bridge_id: u64) {
    let shelves = SHELVES.with(|registry| {
        let mut registry = registry.borrow_mut();
        let keys = registry
            .keys()
            .filter(|(id, _)| *id == bridge_id)
            .cloned()
            .collect::<Vec<_>>();
        keys.into_iter()
            .filter_map(|key| registry.remove(&key))
            .collect::<Vec<_>>()
    });
    for shelf in shelves {
        shelf.window.setDelegate(None);
        shelf.window.close();
    }
}

fn with_shelf(bridge_id: u64, transfer_id: &str, callback: impl FnOnce(&ShelfWindow)) {
    SHELVES.with(|registry| {
        if let Some(shelf) = registry.borrow().get(&(bridge_id, transfer_id.to_owned())) {
            callback(shelf);
        }
    });
}

fn rows_height(count: usize) -> f64 {
    count.max(1) as f64 * STRIDE - GAP
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}
