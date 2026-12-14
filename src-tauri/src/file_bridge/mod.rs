#[cfg(any(target_os = "macos", test))]
mod clipboard_poll;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use std::path::PathBuf;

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
            .map(Self::new)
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

pub fn clipboard_matches(expected: ClipboardObservation) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        crate::pasteboard::try_access(|_| {
            let count = objc2_app_kit::NSPasteboard::generalPasteboard().changeCount();
            Ok(ClipboardGeneration::try_from(count).ok() == Some(expected.generation))
        })?
        .ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        current_clipboard_observation()
            .ok()
            .map(|current| current == expected)
    }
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

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct FileShelfItem {
    pub display_name: String,
    pub is_directory: bool,
}
#[cfg_attr(windows, allow(dead_code))]
#[derive(Clone, Debug)]
pub enum FileBridgeEvent {
    ClipboardPaths {
        generation: ClipboardGeneration,
        paths: Vec<PathBuf>,
    },
    #[cfg(windows)]
    DragStart {
        edge: Edge,
        paths: Vec<PathBuf>,
    },
    #[cfg(windows)]
    DragCancelled {
        edge: Edge,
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
    pub const fn supports_file_shelf(&self) -> bool {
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

    pub fn paths_are_current(&mut self, generation: ClipboardGeneration) -> bool {
        let valid = clipboard_matches(ClipboardObservation {
            generation,
            kind: ClipboardContentKind::Files,
        });
        #[cfg(target_os = "macos")]
        if valid.is_none() && self.last_clipboard_change == Some(generation) {
            self.last_clipboard_change = None;
        }
        valid == Some(true)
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

    pub fn show_file_shelf(
        &self,
        transfer_id: &str,
        items: &[FileOfferItem],
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let items = items
                .iter()
                .map(|item| FileShelfItem {
                    display_name: item.name.clone(),
                    is_directory: item.is_directory,
                })
                .collect::<Vec<_>>();
            self.inner.show_file_shelf(transfer_id, &items)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, items);
            Err("incoming file windows are only available on macOS".to_owned())
        }
    }

    pub fn update_file_shelf(
        &self,
        transfer_id: &str,
        completed_bytes: u64,
        total_bytes: u64,
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.inner
                .update_file_shelf(transfer_id, completed_bytes, total_bytes)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, completed_bytes, total_bytes);
            Ok(())
        }
    }

    pub fn complete_file_shelf(&self, transfer_id: &str, paths: &[PathBuf]) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.inner.complete_file_shelf(transfer_id, paths)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, paths);
            Err("incoming file windows are only available on macOS".to_owned())
        }
    }

    pub fn fail_file_shelf(&self, transfer_id: &str, error: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            self.inner.fail_file_shelf(transfer_id, error)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (transfer_id, error);
            Ok(())
        }
    }
    pub fn shutdown(&self) {
        #[cfg(target_os = "macos")]
        self.inner.shutdown();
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
