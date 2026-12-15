use std::ffi::c_void;

use tokio::sync::mpsc::Sender;

use super::{
    DeviceId, SessionId, Status,
    packet::{CHARACTERISTIC, SIZE},
};
use crate::engine::NetworkEvent;

struct Context {
    status: Status,
    sender: Sender<NetworkEvent>,
    peer: DeviceId,
    session: SessionId,
}

pub(super) struct Radio {
    handle: usize,
    _callbacks: Box<Context>,
}

impl Radio {
    pub(super) fn feedback(&self, packet: &super::handoff::Feedback) {
        if self.handle != 0 {
            unsafe { mm_ble_feedback(self.handle as *mut c_void, packet.as_ptr(), packet.len()) };
        }
    }

    pub fn start(
        service: u128,
        status: Status,
        sender: Sender<NetworkEvent>,
        peer: DeviceId,
        session: SessionId,
    ) -> Self {
        let context = Box::new(Context {
            status,
            sender,
            peer,
            session,
        });
        if cfg!(test) {
            return Self {
                handle: 0,
                _callbacks: context,
            };
        }
        let handle = unsafe {
            mm_ble_start(
                service.to_be_bytes().as_ptr(),
                CHARACTERISTIC.to_be_bytes().as_ptr(),
                (&*context as *const Context).cast(),
                on_state,
                on_packet,
            )
        };
        if handle.is_null() {
            context.status.set(6);
        }
        Self {
            handle: handle as usize,
            _callbacks: context,
        }
    }
}

impl Drop for Radio {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe { mm_ble_stop(self.handle as *mut c_void) };
        }
    }
}

unsafe extern "C" fn on_state(raw: *const c_void, state: u8) {
    if let Some(context) = unsafe { raw.cast::<Context>().as_ref() } {
        context.status.set(state);
    }
}

unsafe extern "C" fn on_packet(raw: *const c_void, bytes: *const u8, len: usize) {
    if bytes.is_null() || len != SIZE {
        return;
    }
    if let Some(context) = unsafe { raw.cast::<Context>().as_ref() } {
        let packet = unsafe { bytes.cast::<[u8; SIZE]>().read() };
        let _ = context.sender.try_send(NetworkEvent::BluetoothPacket(
            context.peer,
            context.session,
            packet,
        ));
    }
}

unsafe extern "C" {
    fn mm_ble_start(
        service: *const u8,
        characteristic: *const u8,
        context: *const c_void,
        state: unsafe extern "C" fn(*const c_void, u8),
        motion: unsafe extern "C" fn(*const c_void, *const u8, usize),
    ) -> *mut c_void;
    fn mm_ble_stop(handle: *mut c_void);
    fn mm_ble_feedback(handle: *mut c_void, bytes: *const u8, len: usize);
}
