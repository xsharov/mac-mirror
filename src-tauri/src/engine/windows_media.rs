use std::{
    cell::RefCell,
    sync::mpsc,
    thread::{self, JoinHandle},
};

use windows::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
            VK_MEDIA_STOP,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PM_NOREMOVE,
            PeekMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
        },
    },
};

use super::{NetworkEvent, protocol::PlaybackKey, tokio_mpsc};

thread_local! {
    static LISTENER: RefCell<Option<Listener>> = const { RefCell::new(None) };
}

struct Listener {
    tx: tokio_mpsc::Sender<NetworkEvent>,
    pressed: u8,
}

fn playback_key(vk: u32) -> Option<PlaybackKey> {
    match VIRTUAL_KEY(u16::try_from(vk).ok()?) {
        VK_MEDIA_PREV_TRACK => Some(PlaybackKey::Previous),
        VK_MEDIA_PLAY_PAUSE => Some(PlaybackKey::PlayPause),
        VK_MEDIA_NEXT_TRACK => Some(PlaybackKey::Next),
        VK_MEDIA_STOP => Some(PlaybackKey::Stop),
        _ => None,
    }
}

impl Listener {
    fn observe(&mut self, command: PlaybackKey, message: u32, consumed: bool) {
        let bit = 1u8 << (command as u8);
        match message {
            WM_KEYUP | WM_SYSKEYUP => self.pressed &= !bit,
            WM_KEYDOWN | WM_SYSKEYDOWN if self.pressed & bit == 0 => {
                self.pressed |= bit;
                if !consumed {
                    let _ = self.tx.try_send(NetworkEvent::LocalMediaKey(command));
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn observe_playback(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    let key = if code == 0 && data.0 != 0 {
        let event = unsafe { &*(data.0 as *const KBDLLHOOKSTRUCT) };
        if event.flags.contains(LLKHF_INJECTED) {
            None
        } else {
            playback_key(event.vkCode)
        }
    } else {
        None
    };
    let result = unsafe { CallNextHookEx(None, code, message, data) };
    if let Some(key) = key {
        LISTENER.with_borrow_mut(|listener| {
            if let Some(listener) = listener {
                listener.observe(key, message.0 as u32, result.0 != 0);
            }
        });
    }
    result
}

pub(super) struct MediaKeys {
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
}

impl MediaKeys {
    pub(super) fn start(tx: tokio_mpsc::Sender<NetworkEvent>) -> Result<Self, String> {
        let (ready, result) = mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("mac-mirror-playback".into())
            .spawn(move || {
                super::priority::configure_listener();
                let mut message = MSG::default();
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
                LISTENER.replace(Some(Listener { tx, pressed: 0 }));
                let hook = match unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(observe_playback), None, 0)
                } {
                    Ok(hook) => hook,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                if ready.send(Ok(unsafe { GetCurrentThreadId() })).is_ok() {
                    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {}
                }
                let _ = unsafe { UnhookWindowsHookEx(hook) };
                LISTENER.take();
            })
            .map_err(|error| error.to_string())?;
        let thread_id = result
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| error.to_string())??;
        Ok(Self {
            thread_id,
            worker: Some(worker),
        })
    }
}

impl Drop for MediaKeys {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished()
                && let Err(error) =
                    unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }
            {
                log::warn!("media listener shutdown failed: {error}");
                return;
            }
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_SNAPSHOT, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
    };

    #[test]
    fn only_playback_controls_are_mirrored_once_per_press() {
        let (tx, mut rx) = tokio_mpsc::channel(8);
        let mut listener = Listener { tx, pressed: 0 };
        for vk in [
            VK_SNAPSHOT,
            VK_VOLUME_UP,
            VK_VOLUME_DOWN,
            VK_VOLUME_MUTE,
            VIRTUAL_KEY(65),
        ] {
            assert!(playback_key(vk.0.into()).is_none());
        }
        for (vk, expected) in [
            (VK_MEDIA_PLAY_PAUSE, PlaybackKey::PlayPause),
            (VK_MEDIA_STOP, PlaybackKey::Stop),
            (VK_MEDIA_NEXT_TRACK, PlaybackKey::Next),
            (VK_MEDIA_PREV_TRACK, PlaybackKey::Previous),
        ] {
            let command = playback_key(vk.0.into()).unwrap();
            assert_eq!(command, expected);
            listener.observe(command, WM_KEYDOWN, false);
            listener.observe(command, WM_KEYDOWN, false);
            listener.observe(command, WM_KEYUP, false);
            listener.observe(command, WM_SYSKEYDOWN, true);
            listener.observe(command, WM_SYSKEYUP, true);
            assert!(matches!(rx.try_recv(),Ok(NetworkEvent::LocalMediaKey(key)) if key==expected));
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn listener_releases_its_message_loop_when_stopped() {
        let (tx, rx) = tokio_mpsc::channel(1);
        let service = MediaKeys::start(tx).unwrap();
        drop(service);
        assert!(rx.is_closed());
    }
}
