use std::{mem::size_of, path::PathBuf};

use crossbeam_channel::Sender;
use windows::{
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINTL, WPARAM},
        System::{
            DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener},
            LibraryLoader::GetModuleHandleW,
            Ole::{
                DROPEFFECT, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize,
                OleUninitialize, RegisterDragDrop, RevokeDragDrop,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
        },
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
                SendInput, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, HTCLIENT,
                HTTRANSPARENT, HWND_TOPMOST, KillTimer, LWA_ALPHA, MA_NOACTIVATE, RegisterClassW,
                SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
                SWP_NOACTIVATE, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowPos,
                UnregisterClassW, WINDOW_EX_STYLE, WM_APP, WM_MOUSEACTIVATE, WM_NCHITTEST,
                WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP,
            },
        },
    },
    core::{PCWSTR, implement, w},
};

use crate::model::Edge;

use super::{ActiveEdges, WindowsFileEvent, native_clipboard::paths_from_data_object};

const WINDOW_CLASS_NAME: PCWSTR = w!("mac-mirror-file-bridge-window");
pub(super) const THREAD_WAKE_MESSAGE: u32 = WM_APP + 0x31;
pub(super) const DRAG_RELEASE_TIMER_ID: usize = 2;
const COMMAND_TIMER_ID: usize = 1;
const COMMAND_TIMER_INTERVAL_MS: u32 = 250;
const DRAG_RELEASE_TIMER_INTERVAL_MS: u32 = 16;
const EDGE_THICKNESS: i32 = 8;

pub(super) struct WindowsHost {
    edges: Vec<EdgeWindow>,
    controller: ControllerWindow,
    class: RegisteredWindowClass,
    _ole: OleApartment,
}

impl WindowsHost {
    pub(super) fn new(
        active_edges: ActiveEdges,
        event_tx: &Sender<WindowsFileEvent>,
    ) -> Result<Self, String> {
        let ole = OleApartment::initialize()?;
        let class = RegisteredWindowClass::register()?;
        let controller = ControllerWindow::create(class.instance)?;
        let edges = create_edge_windows(active_edges, class.instance, event_tx)?;
        Ok(Self {
            edges,
            controller,
            class,
            _ole: ole,
        })
    }

    pub(super) fn controller(&self) -> HWND {
        self.controller.hwnd
    }

    pub(super) fn configure_edges(
        &mut self,
        active_edges: ActiveEdges,
        event_tx: &Sender<WindowsFileEvent>,
    ) -> Result<(), String> {
        self.edges = create_edge_windows(active_edges, self.class.instance, event_tx)?;
        Ok(())
    }

    pub(super) fn start_drag_release_polling(&self) -> Result<(), String> {
        self.controller.start_drag_release_polling()
    }

    pub(super) fn stop_drag_release_polling(&self) {
        self.controller.stop_drag_release_polling();
    }
}

struct OleApartment;

impl OleApartment {
    fn initialize() -> Result<Self, String> {
        unsafe { OleInitialize(None) }.map_err(|error| format!("OleInitialize failed: {error}"))?;
        Ok(Self)
    }
}

impl Drop for OleApartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

struct RegisteredWindowClass {
    instance: HINSTANCE,
}

impl RegisteredWindowClass {
    fn register() -> Result<Self, String> {
        let module = unsafe { GetModuleHandleW(None) }
            .map_err(|error| format!("GetModuleHandleW failed: {error}"))?;
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: WINDOW_CLASS_NAME,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(format!(
                "RegisterClassW failed: {}",
                windows::core::Error::from_thread()
            ));
        }
        Ok(Self { instance })
    }
}

impl Drop for RegisteredWindowClass {
    fn drop(&mut self) {
        let _ = unsafe { UnregisterClassW(WINDOW_CLASS_NAME, Some(self.instance)) };
    }
}

struct ControllerWindow {
    hwnd: HWND,
}

impl ControllerWindow {
    fn create(instance: HINSTANCE) -> Result<Self, String> {
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                WINDOW_CLASS_NAME,
                w!("mac-mirror-file-bridge-controller"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .map_err(|error| format!("create controller window failed: {error}"))?;
        let controller = Self { hwnd };
        unsafe { AddClipboardFormatListener(hwnd) }
            .map_err(|error| format!("AddClipboardFormatListener failed: {error}"))?;
        if unsafe {
            SetTimer(
                Some(hwnd),
                COMMAND_TIMER_ID,
                COMMAND_TIMER_INTERVAL_MS,
                None,
            )
        } == 0
        {
            return Err(format!(
                "SetTimer failed: {}",
                windows::core::Error::from_thread()
            ));
        }
        Ok(controller)
    }

    fn start_drag_release_polling(&self) -> Result<(), String> {
        if unsafe {
            SetTimer(
                Some(self.hwnd),
                DRAG_RELEASE_TIMER_ID,
                DRAG_RELEASE_TIMER_INTERVAL_MS,
                None,
            )
        } == 0
        {
            return Err(format!(
                "SetTimer for drag release failed: {}",
                windows::core::Error::from_thread()
            ));
        }
        Ok(())
    }

    fn stop_drag_release_polling(&self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), DRAG_RELEASE_TIMER_ID) };
    }
}

impl Drop for ControllerWindow {
    fn drop(&mut self) {
        self.stop_drag_release_polling();
        let _ = unsafe { KillTimer(Some(self.hwnd), COMMAND_TIMER_ID) };
        let _ = unsafe { RemoveClipboardFormatListener(self.hwnd) };
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

struct EdgeWindow {
    hwnd: HWND,
    _target: IDropTarget,
}

impl Drop for EdgeWindow {
    fn drop(&mut self) {
        let _ = unsafe { RevokeDragDrop(self.hwnd) };
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn create_edge_windows(
    active_edges: ActiveEdges,
    instance: HINSTANCE,
    event_tx: &Sender<WindowsFileEvent>,
) -> Result<Vec<EdgeWindow>, String> {
    let bounds = virtual_desktop_bounds()?;
    let mut windows = Vec::new();
    for edge in active_edges.iter() {
        let (x, y, width, height) = edge_window_rect(bounds, edge, EDGE_THICKNESS)
            .ok_or_else(|| "virtual desktop has invalid dimensions".to_owned())?;
        let hwnd = create_edge_window(instance, edge, x, y, width, height)?;
        let target: IDropTarget = EdgeDropTarget::new(edge, event_tx.clone()).into();
        if let Err(error) = unsafe { RegisterDragDrop(hwnd, &target) } {
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(format!("RegisterDragDrop for {edge:?} failed: {error}"));
        }
        if let Err(error) = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } {
            let _ = unsafe { RevokeDragDrop(hwnd) };
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(format!("show {edge:?} edge window failed: {error}"));
        }
        windows.push(EdgeWindow {
            hwnd,
            _target: target,
        });
    }
    Ok(windows)
}

fn create_edge_window(
    instance: HINSTANCE,
    edge: Edge,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<HWND, String> {
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            WINDOW_CLASS_NAME,
            w!("mac-mirror-file-edge"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|error| format!("create {edge:?} edge window failed: {error}"))?;
    if let Err(error) = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA) } {
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(format!("configure {edge:?} edge window failed: {error}"));
    }
    Ok(hwnd)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DesktopBounds {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn virtual_desktop_bounds() -> Result<DesktopBounds, String> {
    let bounds = DesktopBounds {
        x: unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) },
        y: unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) },
        width: unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) },
        height: unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) },
    };
    if bounds.width <= 0 || bounds.height <= 0 {
        return Err(format!("invalid virtual desktop bounds: {bounds:?}"));
    }
    Ok(bounds)
}

fn edge_window_rect(
    bounds: DesktopBounds,
    edge: Edge,
    thickness: i32,
) -> Option<(i32, i32, i32, i32)> {
    if bounds.width <= 0 || bounds.height <= 0 || thickness <= 0 {
        return None;
    }
    let horizontal = thickness.min(bounds.width);
    let vertical = thickness.min(bounds.height);
    Some(match edge {
        Edge::Left => (bounds.x, bounds.y, horizontal, bounds.height),
        Edge::Right => (
            bounds.x.checked_add(bounds.width - horizontal)?,
            bounds.y,
            horizontal,
            bounds.height,
        ),
        Edge::Top => (bounds.x, bounds.y, bounds.width, vertical),
        Edge::Bottom => (
            bounds.x,
            bounds.y.checked_add(bounds.height - vertical)?,
            bounds.width,
            vertical,
        ),
    })
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCHITTEST => {
            let left_down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0;
            let right_down = unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) } < 0;
            if left_down || right_down {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

#[implement(IDropTarget)]
struct EdgeDropTarget {
    edge: Edge,
    event_tx: Sender<WindowsFileEvent>,
}

impl EdgeDropTarget {
    fn new(edge: Edge, event_tx: Sender<WindowsFileEvent>) -> Self {
        Self { edge, event_tx }
    }

    fn no_effect(effect: *mut DROPEFFECT) {
        if !effect.is_null() {
            unsafe { *effect = DROPEFFECT_NONE };
        }
    }

    fn failure(&self, context: &'static str, message: String) {
        let _ = self.event_tx.send(WindowsFileEvent::Failure {
            context,
            edge: Some(self.edge),
            message,
        });
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for EdgeDropTarget_Impl {
    fn DragEnter(
        &self,
        data_object: windows::core::Ref<'_, windows::Win32::System::Com::IDataObject>,
        _key_state: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        EdgeDropTarget::no_effect(effect);
        let Some(data_object) = data_object.as_ref() else {
            return Ok(());
        };
        let paths = match paths_from_data_object(data_object) {
            Ok(Some(paths)) if !paths.is_empty() => paths,
            Ok(_) => return Ok(()),
            Err(message) => {
                self.failure("read drag data", message);
                return Ok(());
            }
        };
        cancel_local_drag_and_publish(self.edge, paths, &self.event_tx, inject_escape);
        Ok(())
    }

    fn DragOver(
        &self,
        _key_state: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        EdgeDropTarget::no_effect(effect);
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn Drop(
        &self,
        _data_object: windows::core::Ref<'_, windows::Win32::System::Com::IDataObject>,
        _key_state: MODIFIERKEYS_FLAGS,
        _point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        EdgeDropTarget::no_effect(effect);
        Ok(())
    }
}

fn cancel_local_drag_and_publish(
    edge: Edge,
    paths: Vec<PathBuf>,
    event_tx: &Sender<WindowsFileEvent>,
    cancel: impl FnOnce() -> Result<(), String>,
) {
    match cancel() {
        Ok(()) => {
            let _ = event_tx.send(WindowsFileEvent::DragStart { edge, paths });
            let _ = event_tx.send(WindowsFileEvent::DragCancelled { edge });
        }
        Err(message) => {
            let _ = event_tx.send(WindowsFileEvent::Failure {
                context: "cancel local drag",
                edge: Some(edge),
                message,
            });
        }
    }
}

fn inject_escape() -> Result<(), String> {
    let down = keyboard_input(VK_ESCAPE, Default::default());
    let up = keyboard_input(VK_ESCAPE, KEYEVENTF_KEYUP);
    let inserted = unsafe { SendInput(&[down, up], size_of::<INPUT>() as i32) };
    if inserted == 2 {
        Ok(())
    } else {
        Err(format!(
            "SendInput submitted {inserted} of 2 Escape events ({}); UIPI may be blocking a lower-integrity process",
            windows::core::Error::from_thread()
        ))
    }
}

pub(super) fn left_button_is_down() -> bool {
    (unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) }) < 0
}

fn keyboard_input(
    key: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS,
) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{TryRecvError, unbounded};

    #[test]
    fn edge_rectangles_stay_inside_negative_origin_desktop() {
        let bounds = DesktopBounds {
            x: -1920,
            y: -200,
            width: 3840,
            height: 1280,
        };
        assert_eq!(
            edge_window_rect(bounds, Edge::Left, 8),
            Some((-1920, -200, 8, 1280))
        );
        assert_eq!(
            edge_window_rect(bounds, Edge::Right, 8),
            Some((1912, -200, 8, 1280))
        );
        assert_eq!(
            edge_window_rect(bounds, Edge::Bottom, 8),
            Some((-1920, 1072, 3840, 8))
        );
    }

    #[test]
    fn failed_escape_publishes_only_failure() {
        let (event_tx, event_rx) = unbounded();
        cancel_local_drag_and_publish(
            Edge::Right,
            vec![PathBuf::from(r"C:\source.bin")],
            &event_tx,
            || Err("blocked".to_owned()),
        );
        assert!(matches!(
            event_rx.try_recv().unwrap(),
            WindowsFileEvent::Failure {
                context: "cancel local drag",
                edge: Some(Edge::Right),
                message,
            } if message == "blocked"
        ));
        assert_eq!(event_rx.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn successful_escape_precedes_drag_publication() {
        let (event_tx, event_rx) = unbounded();
        cancel_local_drag_and_publish(
            Edge::Left,
            vec![PathBuf::from(r"C:\source.bin")],
            &event_tx,
            || {
                assert_eq!(event_rx.try_recv(), Err(TryRecvError::Empty));
                Ok(())
            },
        );
        assert!(matches!(
            event_rx.try_recv().unwrap(),
            WindowsFileEvent::DragStart {
                edge: Edge::Left,
                ..
            }
        ));
        assert_eq!(
            event_rx.try_recv().unwrap(),
            WindowsFileEvent::DragCancelled { edge: Edge::Left }
        );
    }
}
