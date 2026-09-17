use std::{cell::Cell, rc::Rc};

use crossbeam_channel::{TryRecvError, unbounded};
use windows::{
    Win32::{
        Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_USEDEFAULTCURSORS, E_NOTIMPL, LRESULT, S_OK},
        System::{
            Com::{
                FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC,
                IEnumSTATDATA, STGMEDIUM,
            },
            Ole::{
                DROPEFFECT, DROPEFFECT_COPY, DoDragDrop, IDropSource, IDropSource_Impl,
                OleInitialize, OleUninitialize,
            },
            SystemServices::MODIFIERKEYS_FLAGS,
            Threading::GetCurrentThreadId,
        },
        UI::{
            Input::KeyboardAndMouse::GetCapture,
            WindowsAndMessaging::{
                CallNextHookEx, CreateWindowExW, DestroyWindow, HHOOK, KBDLLHOOKSTRUCT,
                LLKHF_INJECTED, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
                WM_MOUSEMOVE, WS_POPUP,
            },
        },
    },
    core::{BOOL, HRESULT, Ref, implement, w},
};

use super::*;

#[test]
fn handoff_waits_for_source_capture_release_and_publishes_once() {
    let (event_tx, event_rx) = unbounded();
    let handoff = pending_handoff(event_tx);
    handoff.poll_at(
        Instant::now(),
        |_| Ok(SourceCaptureState::Captured),
        |_| Ok(()),
    );
    assert_eq!(event_rx.try_recv(), Err(TryRecvError::Empty));
    handoff.poll_at(
        Instant::now(),
        |_| Ok(SourceCaptureState::Released),
        |_| panic!("cancel after release"),
    );
    assert!(matches!(
        event_rx.try_recv().unwrap(),
        WindowsFileEvent::DragStart {
            edge: Edge::Right,
            ..
        }
    ));
    assert_eq!(
        event_rx.try_recv().unwrap(),
        WindowsFileEvent::DragCancelled { edge: Edge::Right }
    );
    handoff.poll_at(
        Instant::now(),
        |_| panic!("completed handoff polled again"),
        |_| panic!("cancel after completion"),
    );
    assert_eq!(event_rx.try_recv(), Err(TryRecvError::Empty));
}

#[test]
fn unacknowledged_cancellation_fails_without_starting_remote_drag() {
    let (event_tx, event_rx) = unbounded();
    let handoff = pending_handoff(event_tx);
    handoff.poll_at(
        Instant::now() + CANCEL_TIMEOUT,
        |_| Ok(SourceCaptureState::Captured),
        |_| panic!("cancel after timeout"),
    );
    assert!(matches!(
        event_rx.try_recv().unwrap(),
        WindowsFileEvent::Failure {
            context: "cancel local drag",
            edge: Some(Edge::Right),
            ..
        }
    ));
    assert_eq!(event_rx.try_recv(), Err(TryRecvError::Empty));
    assert!(handoff.pending.borrow().is_none());
}

#[test]
fn cancellation_retries_are_bounded_and_only_target_the_original_capture() {
    let (event_tx, event_rx) = unbounded();
    let handoff = pending_handoff(event_tx);
    let now = Instant::now();
    let attempts = Cell::new(0);
    let cancel = |_| {
        attempts.set(attempts.get() + 1);
        Ok(())
    };
    assert_eq!(handoff.pending.borrow().as_ref().unwrap().attempts, 0);
    handoff.poll_at(now, |_| Ok(SourceCaptureState::Captured), cancel);
    handoff.poll_at(
        now + Duration::from_millis(16),
        |_| Ok(SourceCaptureState::Captured),
        cancel,
    );
    assert_eq!(attempts.get(), 1);
    handoff.poll_at(
        now + CANCEL_RETRY_INTERVAL,
        |_| Ok(SourceCaptureState::Captured),
        cancel,
    );
    assert_eq!(attempts.get(), 2);
    handoff.poll_at(
        now + CANCEL_TIMEOUT,
        |_| Ok(SourceCaptureState::Captured),
        cancel,
    );
    assert_eq!(attempts.get(), 2);
    assert!(matches!(
        event_rx.try_recv().unwrap(),
        WindowsFileEvent::Failure { .. }
    ));
    assert!(handoff.pending.borrow().is_none());
}

#[test]
fn capture_transfer_does_not_confirm_cancellation_or_target_the_new_window() {
    let (event_tx, event_rx) = unbounded();
    let handoff = pending_handoff(event_tx);
    handoff.poll_at(
        Instant::now(),
        |_| {
            Ok(SourceCaptureState::Transferred(HWND(
                std::ptr::dangling_mut(),
            )))
        },
        |_| panic!("Escape must not be sent to transferred capture"),
    );
    assert!(matches!(
        event_rx.try_recv().unwrap(),
        WindowsFileEvent::Failure { .. }
    ));
    assert_eq!(event_rx.try_recv(), Err(TryRecvError::Empty));
    assert!(handoff.pending.borrow().is_none());
}

fn pending_handoff(event_tx: Sender<WindowsFileEvent>) -> DragHandoff {
    let handoff = DragHandoff::new(HWND::default(), event_tx);
    handoff.pending.replace(Some(PendingDrag {
        source: SourceCapture {
            window: HWND::default(),
            thread_id: 0,
        },
        edge: Edge::Right,
        paths: vec![PathBuf::from(r"C:\source.bin")],
        deadline: Instant::now() + CANCEL_TIMEOUT,
        next_attempt: Instant::now(),
        attempts: 0,
    }));
    handoff
}

#[test]
#[ignore = "requires an isolated native OLE test process with a watchdog"]
fn posted_escape_cancels_native_ole_drag_with_keyboard_capture_hook() {
    let _native = NativeTest::new();
    let saw_escape = Rc::new(Cell::new(false));
    let source: IDropSource = TestDragSource {
        saw_escape: Rc::clone(&saw_escape),
        deadline: Instant::now() + CANCEL_TIMEOUT,
    }
    .into();
    let thread_id = unsafe { GetCurrentThreadId() };
    let cancel = std::thread::spawn(move || {
        for _ in 0..100 {
            if let Ok(source) = SourceCapture::for_thread(thread_id) {
                return post_escape(source.window);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("OLE did not acquire capture".to_owned())
    });
    let data: IDataObject = EmptyDataObject.into();
    let mut effect = DROPEFFECT::default();
    let result = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
    cancel.join().unwrap().unwrap();
    assert_eq!(result, DRAGDROP_S_CANCEL);
    assert!(
        saw_escape.get(),
        "OLE did not observe the source-targeted Escape"
    );
    assert!(unsafe { GetCapture() }.is_invalid());
}

struct NativeTest {
    window: HWND,
    hook: HHOOK,
}

impl NativeTest {
    fn new() -> Self {
        unsafe { OleInitialize(None) }.unwrap();
        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("drag cancellation test"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(block_keyboard), None, 0) }.unwrap();
        assert_ne!(
            unsafe { SetTimer(Some(window), 4, 20, Some(wake_drag_loop)) },
            0
        );
        Self { window, hook }
    }
}

impl Drop for NativeTest {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.window), 4);
            let _ = UnhookWindowsHookEx(self.hook);
            let _ = DestroyWindow(self.window);
            OleUninitialize();
        }
    }
}

unsafe extern "system" fn wake_drag_loop(_window: HWND, _message: u32, _timer: usize, _time: u32) {
    let capture = unsafe { GetCapture() };
    if !capture.is_invalid() {
        let _ = unsafe { PostMessageW(Some(capture), WM_MOUSEMOVE, WPARAM(0), LPARAM(0)) };
    }
}

unsafe extern "system" fn block_keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let keyboard = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    if keyboard.flags.contains(LLKHF_INJECTED) && keyboard.vkCode == VK_ESCAPE.0 as u32 {
        return LRESULT(1);
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[implement(IDropSource)]
struct TestDragSource {
    saw_escape: Rc<Cell<bool>>,
    deadline: Instant,
}

#[allow(non_snake_case)]
impl IDropSource_Impl for TestDragSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, _state: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() {
            self.saw_escape.set(true);
            return DRAGDROP_S_CANCEL;
        }
        if Instant::now() >= self.deadline {
            DRAGDROP_S_CANCEL
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDataObject)]
struct EmptyDataObject;

#[allow(non_snake_case)]
impl IDataObject_Impl for EmptyDataObject_Impl {
    fn GetData(&self, _: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        Err(E_NOTIMPL.into())
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, _: *const FORMATETC) -> HRESULT {
        E_NOTIMPL
    }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
        E_NOTIMPL
    }
    fn SetData(
        &self,
        _: *const FORMATETC,
        _: *const STGMEDIUM,
        _: BOOL,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
        Err(E_NOTIMPL.into())
    }
    fn DAdvise(
        &self,
        _: *const FORMATETC,
        _: u32,
        _: Ref<'_, IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(E_NOTIMPL.into())
    }
    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}
