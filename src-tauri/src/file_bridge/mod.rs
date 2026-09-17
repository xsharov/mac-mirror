#[cfg(any(target_os = "macos", test))]
mod clipboard_poll;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(test, not(target_os = "macos")))]
#[path = "macos/test_support.rs"]
mod macos_state_tests;
#[cfg(windows)]
mod windows;

use std::path::{Path, PathBuf};

use crate::{model::Edge, protocol::FileOfferItem};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipboardGeneration(u64);

impl ClipboardGeneration {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[cfg(test)]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<isize> for ClipboardGeneration {
    type Error = &'static str;

    fn try_from(value: isize) -> Result<Self, Self::Error> {
        u64::try_from(value)
            .map(Self)
            .map_err(|_| "clipboard generation must not be negative")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardContentKind {
    Regular,
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardObservation {
    pub generation: ClipboardGeneration,
    pub kind: ClipboardContentKind,
}

pub fn current_clipboard_observation() -> Result<ClipboardObservation, String> {
    #[cfg(target_os = "macos")]
    let (generation, contains_files) = macos::MacFileBridge::clipboard_observation()?;
    #[cfg(windows)]
    let (generation, contains_files) =
        windows::current_clipboard_state().map(|(generation, contains_files)| {
            (ClipboardGeneration::new(generation), contains_files)
        })?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        Ok(ClipboardObservation {
            generation,
            kind: if contains_files {
                ClipboardContentKind::Files
            } else {
                ClipboardContentKind::Regular
            },
        })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err("clipboard generations are supported on Windows and macOS".to_owned())
    }
}

#[derive(Clone, Debug, Default)]
pub struct ClipboardGenerationArbiter {
    latest: Option<ClipboardObservation>,
}

impl ClipboardGenerationArbiter {
    #[cfg(test)]
    pub const fn latest(&self) -> Option<ClipboardObservation> {
        self.latest
    }

    pub fn observe(&mut self, generation: ClipboardGeneration, kind: ClipboardContentKind) -> bool {
        let observation = ClipboardObservation { generation, kind };
        let accepted = match self.latest {
            None => true,
            Some(latest) => generation != latest.generation,
        };
        if accepted {
            self.latest = Some(observation);
        }
        accepted
    }
}

#[derive(Clone, Debug)]
pub struct PromiseDestination {
    pub promise_id: String,
    pub destination_path: PathBuf,
}

#[cfg_attr(windows, allow(dead_code))]
#[derive(Clone, Debug)]
pub enum FileBridgeEvent {
    ClipboardPaths {
        generation: ClipboardGeneration,
        paths: Vec<PathBuf>,
    },
    DragStart {
        edge: Edge,
        paths: Vec<PathBuf>,
    },
    DragCancelled {
        edge: Edge,
    },
    DragButtonReleased {
        transfer_id: String,
    },
    RemoteDragDropped {
        transfer_id: String,
        destinations: Vec<PromiseDestination>,
    },
    RemoteDragCancelled {
        transfer_id: String,
    },
    RemoteDragFailed {
        transfer_id: String,
        error: String,
    },
    Failure(String),
}

pub struct FileBridge {
    #[cfg(windows)]
    inner: windows::WindowsFileBridge,
    #[cfg(target_os = "macos")]
    inner: macos::MacFileBridge,
    #[cfg(target_os = "macos")]
    last_clipboard_change: Option<ClipboardGeneration>,
    #[cfg(target_os = "macos")]
    suppressed_clipboard_change: Option<ClipboardGeneration>,
    #[cfg(target_os = "macos")]
    clipboard_poll: clipboard_poll::ClipboardPoll,
}

impl FileBridge {
    pub const fn supports_native_drag(&self) -> bool {
        cfg!(target_os = "macos")
    }

    pub fn start(
        app: tauri::AppHandle,
        edges: impl IntoIterator<Item = Edge>,
    ) -> Result<Self, String> {
        #[cfg(windows)]
        {
            let _ = app;
            let inner = windows::WindowsFileBridge::start(windows::ActiveEdges::from_edges(edges))
                .map_err(|error| error.to_string())?;
            Ok(Self { inner })
        }
        #[cfg(target_os = "macos")]
        {
            let _ = edges.into_iter().count();
            let inner = macos::MacFileBridge::new(app, "main");
            let clipboard_reader = inner.clone();
            let clipboard_poll = clipboard_poll::ClipboardPoll::start(move |last_generation| {
                let observation = current_clipboard_observation()?;
                if last_generation == Some(observation.generation) {
                    return Ok(None);
                }
                let paths = if observation.kind == ClipboardContentKind::Files {
                    let snapshot = clipboard_reader.read_clipboard_snapshot()?;
                    if snapshot.generation != observation.generation {
                        return Ok(None);
                    }
                    snapshot.paths
                } else {
                    Vec::new()
                };
                Ok(Some(clipboard_poll::ClipboardPollSnapshot {
                    generation: observation.generation,
                    paths,
                }))
            })?;
            Ok(Self {
                inner,
                last_clipboard_change: None,
                suppressed_clipboard_change: None,
                clipboard_poll,
            })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (app, edges.into_iter().count());
            Err("file bridging is supported on Windows and macOS".to_owned())
        }
    }

    pub fn configure_edges(&self, edges: impl IntoIterator<Item = Edge>) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner
                .configure_edges(windows::ActiveEdges::from_edges(edges))
                .map_err(|error| error.to_string())
        }
        #[cfg(not(windows))]
        {
            let _ = edges.into_iter().count();
            Ok(())
        }
    }

    pub fn arm_drag_release_latch(&self, transfer_id: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner
                .arm_drag_release_latch(transfer_id)
                .map_err(|error| error.to_string())
        }
        #[cfg(not(windows))]
        {
            let _ = transfer_id;
            Ok(())
        }
    }

    pub fn cancel_drag_release_latch(&self, transfer_id: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner
                .cancel_drag_release_latch(transfer_id)
                .map_err(|error| error.to_string())
        }
        #[cfg(not(windows))]
        {
            let _ = transfer_id;
            Ok(())
        }
    }

    pub fn scan_clipboard(&mut self) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner
                .scan_clipboard()
                .map_err(|error| error.to_string())
        }
        #[cfg(target_os = "macos")]
        {
            self.clipboard_poll.request_scan();
            Ok(())
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Ok(())
        }
    }

    pub fn current_clipboard_observation(&self) -> Result<ClipboardObservation, String> {
        current_clipboard_observation()
    }

    pub fn set_clipboard_paths(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.inner
                .set_clipboard_paths(paths.iter().cloned())
                .map_err(|error| error.to_string())
        }
        #[cfg(target_os = "macos")]
        {
            let change_count = self.inner.set_clipboard_paths(paths)?;
            self.last_clipboard_change = Some(change_count);
            self.suppressed_clipboard_change = Some(change_count);
            self.clipboard_poll.request_scan();
            Ok(())
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = paths;
            Ok(())
        }
    }

    pub fn begin_drag(&self, transfer_id: &str, items: &[FileOfferItem]) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let items = items
                .iter()
                .enumerate()
                .map(|(index, item)| macos::DragItem {
                    promise_id: format!("{transfer_id}:{index}"),
                    display_name: item.name.clone(),
                    content_type: if item.is_directory {
                        "public.folder".to_owned()
                    } else {
                        "public.data".to_owned()
                    },
                    is_directory: item.is_directory,
                })
                .collect();
            self.inner.begin_drag(macos::DragOffer {
                drag_id: transfer_id.to_owned(),
                items,
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, items);
            Err("native Finder drag is only available on macOS".to_owned())
        }
    }

    pub fn complete_promise(
        &self,
        transfer_id: &str,
        promise_id: &str,
        destination: &Path,
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.inner
                .complete_promise(transfer_id, promise_id, destination)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, promise_id, destination);
            Ok(())
        }
    }

    pub fn fail_promise(
        &self,
        transfer_id: &str,
        promise_id: &str,
        destination: &Path,
        error: &str,
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.inner
                .fail_promise(transfer_id, promise_id, destination, error)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, promise_id, destination, error);
            Ok(())
        }
    }

    pub fn cancel_drag(&self, transfer_id: &str, error: &str) {
        #[cfg(target_os = "macos")]
        {
            let _ = self.inner.fail_drag(transfer_id, error);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, error);
        }
    }

    pub fn shutdown(&self) {
        #[cfg(target_os = "macos")]
        self.inner.shutdown("application is shutting down");
    }

    pub fn try_recv(&mut self) -> Result<Option<FileBridgeEvent>, String> {
        #[cfg(windows)]
        {
            self.inner
                .try_recv()
                .map(|event| event.map(map_windows_event))
                .map_err(|error| error.to_string())
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(event) = self.inner.try_recv_event() {
                if let Some(event) = map_macos_event(event) {
                    return Ok(Some(event));
                }
            }
            if let Some(snapshot) = self.clipboard_poll.poll(self.last_clipboard_change)?
                && self.last_clipboard_change != Some(snapshot.generation)
            {
                self.last_clipboard_change = Some(snapshot.generation);
                let suppressed =
                    self.suppressed_clipboard_change.take() == Some(snapshot.generation);
                if !suppressed && !snapshot.paths.is_empty() {
                    return Ok(Some(FileBridgeEvent::ClipboardPaths {
                        generation: snapshot.generation,
                        paths: snapshot.paths,
                    }));
                }
            }
            Ok(None)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Ok(None)
        }
    }
}

#[cfg(windows)]
fn map_windows_event(event: windows::WindowsFileEvent) -> FileBridgeEvent {
    match event {
        windows::WindowsFileEvent::ClipboardPaths { generation, paths } => {
            FileBridgeEvent::ClipboardPaths {
                generation: ClipboardGeneration::new(generation),
                paths,
            }
        }
        windows::WindowsFileEvent::DragStart { edge, paths } => {
            FileBridgeEvent::DragStart { edge, paths }
        }
        windows::WindowsFileEvent::DragCancelled { edge } => {
            FileBridgeEvent::DragCancelled { edge }
        }
        windows::WindowsFileEvent::DragButtonReleased { transfer_id } => {
            FileBridgeEvent::DragButtonReleased { transfer_id }
        }
        windows::WindowsFileEvent::Failure {
            context,
            edge,
            message,
        } => FileBridgeEvent::Failure(match edge {
            Some(edge) => format!("{context} at {edge:?}: {message}"),
            None => format!("{context}: {message}"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_negative_native_generations() {
        assert!(ClipboardGeneration::try_from(-1_isize).is_err());
        assert_eq!(ClipboardGeneration::try_from(0_isize).unwrap().get(), 0);
        assert_eq!(ClipboardGeneration::try_from(42_isize).unwrap().get(), 42);
    }

    #[test]
    fn distinct_generations_are_opaque_and_accepted() {
        let mut arbiter = ClipboardGenerationArbiter::default();
        assert!(arbiter.observe(ClipboardGeneration::new(12), ClipboardContentKind::Regular));
        assert!(arbiter.observe(ClipboardGeneration::new(11), ClipboardContentKind::Files));
        assert_eq!(
            arbiter.latest(),
            Some(ClipboardObservation {
                generation: ClipboardGeneration::new(11),
                kind: ClipboardContentKind::Files,
            })
        );
    }

    #[test]
    fn newer_files_supersede_regular_clipboard() {
        let mut arbiter = ClipboardGenerationArbiter::default();
        assert!(arbiter.observe(ClipboardGeneration::new(20), ClipboardContentKind::Regular));
        assert!(arbiter.observe(ClipboardGeneration::new(21), ClipboardContentKind::Files));
        assert_eq!(
            arbiter.latest(),
            Some(ClipboardObservation {
                generation: ClipboardGeneration::new(21),
                kind: ClipboardContentKind::Files,
            })
        );
    }

    #[test]
    fn one_generation_is_never_processed_twice() {
        let generation = ClipboardGeneration::new(30);
        let mut regular_first = ClipboardGenerationArbiter::default();
        assert!(regular_first.observe(generation, ClipboardContentKind::Regular));
        assert!(!regular_first.observe(generation, ClipboardContentKind::Files));
        assert!(!regular_first.observe(generation, ClipboardContentKind::Regular));

        let mut files_first = ClipboardGenerationArbiter::default();
        assert!(files_first.observe(generation, ClipboardContentKind::Files));
        assert!(!files_first.observe(generation, ClipboardContentKind::Regular));
        assert!(!files_first.observe(generation, ClipboardContentKind::Files));
    }

    #[test]
    fn wrapped_generation_is_a_distinct_opaque_token() {
        let mut arbiter = ClipboardGenerationArbiter::default();
        assert!(arbiter.observe(
            ClipboardGeneration::new(u32::MAX.into()),
            ClipboardContentKind::Regular
        ));
        assert!(arbiter.observe(ClipboardGeneration::new(0), ClipboardContentKind::Files));
    }
}

#[cfg(target_os = "macos")]
fn map_macos_event(event: macos::MacFileBridgeEvent) -> Option<FileBridgeEvent> {
    match event {
        macos::MacFileBridgeEvent::Started { .. } => None,
        macos::MacFileBridgeEvent::Dropped {
            drag_id,
            destinations,
        } => Some(FileBridgeEvent::RemoteDragDropped {
            transfer_id: drag_id,
            destinations: destinations
                .into_iter()
                .map(|destination| PromiseDestination {
                    promise_id: destination.promise_id,
                    destination_path: destination.destination_path,
                })
                .collect(),
        }),
        macos::MacFileBridgeEvent::Cancelled { drag_id } => {
            Some(FileBridgeEvent::RemoteDragCancelled {
                transfer_id: drag_id,
            })
        }
        macos::MacFileBridgeEvent::Ended { .. } => None,
        macos::MacFileBridgeEvent::Failed { drag_id, error, .. } => {
            Some(FileBridgeEvent::RemoteDragFailed {
                transfer_id: drag_id,
                error,
            })
        }
    }
}
