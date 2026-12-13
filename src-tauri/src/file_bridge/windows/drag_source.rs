use std::mem::size_of;

use windows::{
    Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            FindWindowExW, GUITHREADINFO, GetClassNameW, GetGUIThreadInfo,
            GetWindowThreadProcessId, HWND_MESSAGE,
        },
    },
    core::{PCWSTR, w},
};

const OLE_WINDOW: PCWSTR = w!("CLIPBRDWNDCLASS");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SourceCapture {
    pub(super) window: HWND,
    pub(super) thread_id: u32,
}

#[derive(Clone, Copy)]
pub(super) enum SourceCaptureState {
    Captured,
    Released,
    Transferred(HWND),
}

impl SourceCapture {
    pub(super) fn find() -> Result<Option<Self>, String> {
        let foreground = capture_window(0).ok().filter(|window| !window.is_invalid());
        let source = Self::find_ole(foreground)?;
        if let Some(source) = source {
            crate::diagnostics::event(
                "win.source_capture",
                serde_json::json!({
                    "source_thread":source.thread_id,
                    "capture_window":source.window.0 as usize,
                    "foreground_match":foreground == Some(source.window),
                }),
            );
        }
        Ok(source)
    }

    pub(super) fn find_ole(foreground: Option<HWND>) -> Result<Option<Self>, String> {
        let mut candidate = foreground
            .filter(|window| is_ole_window(*window))
            .and_then(Self::verified);
        for parent in [Some(HWND_MESSAGE), None] {
            let mut previous = None;
            while let Ok(window) =
                unsafe { FindWindowExW(parent, previous, OLE_WINDOW, PCWSTR::null()) }
            {
                previous = Some(window);
                if let Some(source) = Self::verified(window) {
                    accept_unique(&mut candidate, source)?;
                }
            }
        }
        Ok(candidate)
    }

    fn verified(window: HWND) -> Option<Self> {
        let thread_id = unsafe { GetWindowThreadProcessId(window, None) };
        if thread_id == 0 || capture_window(thread_id).ok()? != window {
            return None;
        }
        Some(Self { window, thread_id })
    }

    pub(super) fn state(self) -> Result<SourceCaptureState, String> {
        let window = capture_window(self.thread_id)?;
        if window.is_invalid() {
            Ok(SourceCaptureState::Released)
        } else if window == self.window
            && unsafe { GetWindowThreadProcessId(window, None) } == self.thread_id
            && is_ole_window(window)
        {
            Ok(SourceCaptureState::Captured)
        } else {
            Ok(SourceCaptureState::Transferred(window))
        }
    }
}

fn accept_unique(slot: &mut Option<SourceCapture>, source: SourceCapture) -> Result<(), String> {
    if slot.is_some_and(|candidate| candidate != source) {
        return Err("multiple applications own a drag capture".to_owned());
    }
    *slot = Some(source);
    Ok(())
}

fn is_ole_window(window: HWND) -> bool {
    let mut name = [0u16; 64];
    let len = unsafe { GetClassNameW(window, &mut name) };
    len > 0
        && name[..len as usize]
            .iter()
            .copied()
            .eq("CLIPBRDWNDCLASS".encode_utf16())
}

fn capture_window(thread_id: u32) -> Result<HWND, String> {
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(thread_id, &mut info) }
        .map_err(|error| format!("could not inspect source drag thread: {error}"))?;
    Ok(info.hwndCapture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_drag_captures_are_not_resolved_by_search_order() {
        let first = SourceCapture {
            window: HWND(std::ptr::dangling_mut()),
            thread_id: 1,
        };
        let other = SourceCapture {
            window: HWND(std::ptr::dangling_mut()),
            thread_id: 2,
        };
        let mut candidate = Some(first);
        accept_unique(&mut candidate, first).unwrap();
        assert!(accept_unique(&mut candidate, other).is_err());
    }
}
