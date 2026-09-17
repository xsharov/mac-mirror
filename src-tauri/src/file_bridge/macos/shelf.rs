mod row;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSFont, NSScrollView,
    NSTextField, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};

use crate::file_bridge::FileShelfItem;
use row::ShelfRow;

type ShelfKey = (u64, String);

struct ShelfWindow {
    window: Retained<NSWindow>,
    status: Retained<NSTextField>,
    all: Retained<ShelfRow>,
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
                        !shelf.all.is_dragging() && !shelf.rows.iter().any(|row| row.is_dragging())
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
    let width = 560.0;
    let height = 420.0;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect(0.0, 0.0, width, height),
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Mac Mirror — Received files"));
    window.setContentMinSize(NSSize::new(420.0, 300.0));
    window.setOpaque(true);
    window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
    let content = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, width, height));
    let header = label(
        mtm,
        "Files from Windows",
        rect(20.0, height - 44.0, width - 40.0, 26.0),
        20.0,
    );
    let top_mask =
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin;
    header.setAutoresizingMask(top_mask);
    content.addSubview(&header);
    let status = label(
        mtm,
        "Receiving files… You can drag them once they are ready.",
        rect(20.0, height - 92.0, width - 40.0, 40.0),
        12.0,
    );
    status.setMaximumNumberOfLines(2);
    status.setAutoresizingMask(top_mask);
    status.setTextColor(Some(&NSColor::secondaryLabelColor()));
    content.addSubview(&status);
    let all = ShelfRow::new(
        mtm,
        rect(20.0, height - 129.0, width - 40.0, 28.0),
        &transfer_id,
        &format!(
            "Drag all {} item{}",
            items.len(),
            if items.len() == 1 { "" } else { "s" }
        ),
        &status,
    );
    all.setAutoresizingMask(top_mask);
    content.addSubview(&all);
    let scroll = NSScrollView::initWithFrame(
        NSScrollView::alloc(mtm),
        rect(18.0, 18.0, width - 36.0, height - 158.0),
    );
    scroll.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    scroll.setHasVerticalScroller(true);
    scroll.setHasHorizontalScroller(false);
    scroll.setAutohidesScrollers(true);
    scroll.setDrawsBackground(false);
    let document = mtm.alloc::<ShelfDocument>().set_ivars(());
    let document: Retained<ShelfDocument> = unsafe {
        msg_send![super(document), initWithFrame: rect(0.0, 0.0, width - 56.0, (items.len() as f64 * 38.0).max(1.0))]
    };
    document.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    let mut rows = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let icon = if item.is_directory { "📁" } else { "📄" };
        let row = ShelfRow::new(
            mtm,
            rect(4.0, index as f64 * 38.0 + 8.0, width - 68.0, 28.0),
            &transfer_id,
            &format!("{icon}   {}", item.display_name),
            &status,
        );
        row.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        document.addSubview(&row);
        rows.push(row);
    }
    scroll.setDocumentView(Some(&document));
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
                status,
                all,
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
        let percentage = if total == 0 {
            0
        } else {
            ((completed as f64 / total as f64) * 100.0).min(100.0) as u64
        };
        shelf.status.setStringValue(&NSString::from_str(&format!(
            "Receiving files… {percentage}% · {:.1} / {:.1} MB",
            completed as f64 / 1_000_000.0,
            total as f64 / 1_000_000.0,
        )));
    });
}

pub(super) fn complete(bridge_id: u64, transfer_id: &str, paths: Vec<PathBuf>) {
    with_shelf(bridge_id, transfer_id, |shelf| {
        if paths.len() != shelf.rows.len() {
            shelf.status.setStringValue(&NSString::from_str(
                "The received file list is incomplete. Open Transfers for details.",
            ));
            return;
        }
        for (row, path) in shelf.rows.iter().zip(&paths) {
            row.set_paths(vec![path.clone()]);
        }
        shelf.all.set_paths(paths);
        shelf.status.setStringValue(&NSString::from_str(
            "Ready. Drag a file or drag all files to Finder or another app.",
        ));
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
            .status
            .setStringValue(&NSString::from_str(&format!("Transfer failed: {error}")));
        shelf.status.setTextColor(Some(&NSColor::systemRedColor()));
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

fn label(
    mtm: MainThreadMarker,
    title: &str,
    frame: NSRect,
    font_size: f64,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(title), mtm);
    label.setFrame(frame);
    label.setFont(Some(&NSFont::systemFontOfSize(font_size)));
    label
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}
