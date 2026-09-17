use std::path::PathBuf;

use crate::file_bridge::ClipboardGeneration;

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
