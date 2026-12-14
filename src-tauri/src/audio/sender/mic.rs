use super::RuntimeState;
use crate::audio::virtual_input::VirtualInput;
use audio_mirror_wire::microphone::{self, Request};
use std::net::UdpSocket;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Controller {
    request: Option<Request>,
    heartbeat: Option<Instant>,
    received: Option<Instant>,
    input: Option<VirtualInput>,
}

impl Controller {
    pub(super) fn tick(&mut self, socket: &UdpSocket, runtime: &Mutex<RuntimeState>) {
        let request = {
            let state = runtime.lock().unwrap_or_else(|e| e.into_inner());
            state.microphone.map(|token| Request {
                stream: state.stream,
                token,
                enabled: true,
            })
        };
        if self.request != request {
            self.close(socket, runtime);
            self.request = request;
        }
        let Some(request) = self.request else { return };
        if self
            .received
            .is_some_and(|time| time.elapsed() >= Duration::from_secs(1))
        {
            self.release(runtime);
        }
        if self
            .heartbeat
            .is_none_or(|time| time.elapsed() >= Duration::from_millis(200))
        {
            if let Err(e) = socket.send(&request.encode()) {
                self.fail(
                    runtime,
                    format!("Could not request the Windows microphone: {e}"),
                );
            }
            self.heartbeat = Some(Instant::now());
        }
    }

    pub(super) fn packet(&mut self, bytes: &[u8], runtime: &Mutex<RuntimeState>) {
        let Some(request) = self.request else { return };
        let Some((sequence, samples)) = microphone::decode(bytes, request.token) else {
            return;
        };
        if runtime.lock().unwrap_or_else(|e| e.into_inner()).microphone != Some(request.token) {
            return;
        }
        if self.input.is_none() {
            match VirtualInput::start() {
                Ok(input) => self.input = Some(input),
                Err(e) => return self.fail(runtime, e),
            }
        }
        let input = self.input.as_mut().unwrap();
        if let Err(e) = input.push(sequence, samples) {
            self.fail(runtime, e);
            return;
        }
        self.received = Some(Instant::now());
        runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .microphone_live = true;
    }

    fn fail(&self, runtime: &Mutex<RuntimeState>, error: String) {
        let mut state = runtime.lock().unwrap_or_else(|e| e.into_inner());
        if state.microphone == self.request.map(|request| request.token) {
            state.microphone = None;
            state.microphone_error = Some(error);
            state.microphone_live = false;
        }
    }

    fn release(&mut self, runtime: &Mutex<RuntimeState>) {
        let error = self
            .input
            .take()
            .and_then(|mut input| input.restore().err());
        self.received = None;
        let mut state = runtime.lock().unwrap_or_else(|e| e.into_inner());
        state.microphone_live = false;
        if let Some(error) = error {
            state.microphone_error = Some(error);
            state.microphone = None;
        }
    }

    fn close(&mut self, socket: &UdpSocket, runtime: &Mutex<RuntimeState>) {
        if let Some(mut request) = self.request.take() {
            request.enabled = false;
            let _ = socket.send(&request.encode());
        }
        self.heartbeat = None;
        self.release(runtime);
    }

    pub(super) fn shutdown(&mut self, socket: &UdpSocket, runtime: &Mutex<RuntimeState>) {
        self.close(socket, runtime);
        runtime.lock().unwrap_or_else(|e| e.into_inner()).microphone = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn microphone_uses_the_stream_socket_and_stops_on_shutdown() {
        let windows = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        windows
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mac = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        mac.connect(windows.local_addr().unwrap()).unwrap();
        let runtime = Mutex::new(RuntimeState::stopped());
        let mut controller = Controller::default();
        controller.tick(&mac, &runtime);
        assert!(controller.request.is_none());
        {
            let mut state = runtime.lock().unwrap();
            state.stream = 11;
            state.microphone = Some(42);
        }
        let receive = || {
            let mut bytes = [0; 32];
            let (len, from) = windows.recv_from(&mut bytes).unwrap();
            assert_eq!(from, mac.local_addr().unwrap());
            Request::decode(&bytes[..len]).unwrap()
        };
        controller.tick(&mac, &runtime);
        let request = Request {
            stream: 11,
            token: 42,
            enabled: true,
        };
        assert_eq!(receive(), request);
        let old_packet = microphone::encode(41, 0, &[1; microphone::SAMPLES]);
        controller.packet(&old_packet, &runtime);
        assert!(controller.input.is_none());
        assert!(runtime.lock().unwrap().microphone_error.is_none());
        controller.shutdown(&mac, &runtime);
        assert_eq!(
            receive(),
            Request {
                enabled: false,
                ..request
            }
        );
        assert!(runtime.lock().unwrap().microphone.is_none());
    }
}
