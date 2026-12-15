use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, E_POINTER, ERROR_TIMEOUT, GetLastError, HANDLE, WAIT_FAILED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    ActivateAudioInterfaceAsync, DEVINTERFACE_AUDIO_RENDER, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioClient, IAudioRenderClient, WAVEFORMATEX,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize, StringFromIID,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::core::{HRESULT, Interface, PCWSTR, Ref, implement, w};

use super::jitter::JitterBuffer;
use super::{AudioError, CHANNELS, Packet, SAMPLE_RATE, Stats, StreamGain};

const WAIT_MILLISECONDS: u32 = 20;
const BYTES_PER_SAMPLE: u16 = 4;
const MAX_BUFFER_FRAMES: usize = 48_000;

pub(crate) fn run(
    packets: Receiver<Packet>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    ready: SyncSender<Result<(), AudioError>>,
    target_packets: usize,
    gain: StreamGain,
) -> Result<(), AudioError> {
    let result = run_inner(packets, stats, stop, &ready, target_packets, &gain);
    if let Err(error) = &result {
        let _ = ready.send(Err(error.clone()));
    }
    result
}

fn run_inner(
    packets: Receiver<Packet>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    ready: &SyncSender<Result<(), AudioError>>,
    target_packets: usize,
    gain: &StreamGain,
) -> Result<(), AudioError> {
    let _com = ComApartment::enter()?;
    let mut mmcss = Mmcss::enter()?;
    let mut output = WasapiOutput::open()?;
    let buffer_frames = usize::try_from(output.buffer_frames)
        .ok()
        .filter(|frames| *frames > 0 && *frames <= MAX_BUFFER_FRAMES)
        .ok_or(AudioError::InvalidBufferSize)?;
    let mut scratch = vec![[0.0_f32; 2]; buffer_frames];
    let mut jitter = JitterBuffer::new(stats, target_packets);
    drain_packets(&packets, &mut jitter);
    output.write_available(&mut jitter, &mut scratch, gain)?;
    output.start()?;
    ready.send(Ok(())).map_err(|_| AudioError::WorkerExited)?;
    let worker_result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        let wait = unsafe { WaitForSingleObject(output.event.handle, WAIT_MILLISECONDS) };
        drain_packets(&packets, &mut jitter);
        if wait == WAIT_OBJECT_0 || wait == WAIT_TIMEOUT {
            if let Err(error) = output.write_available(&mut jitter, &mut scratch, gain) {
                break Err(error);
            }
            continue;
        }
        if wait == WAIT_FAILED {
            break Err(last_error("wait_for_wasapi_event"));
        }
        break Err(AudioError::Native {
            stage: "wait_for_wasapi_event",
            code: wait.0 as i32,
        });
    };
    let stop_result = output.stop();
    let mmcss_result = mmcss.revert();
    worker_result.and(stop_result).and(mmcss_result)
}

fn drain_packets(packets: &Receiver<Packet>, jitter: &mut JitterBuffer) {
    loop {
        match packets.try_recv() {
            Ok(packet) => jitter.push(packet, Instant::now()),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return,
        }
    }
}

struct ComApartment;

impl ComApartment {
    fn enter() -> Result<Self, AudioError> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|error| native_error("co_initialize", error))?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Mmcss {
    handle: Option<HANDLE>,
}

impl Mmcss {
    fn enter() -> Result<Self, AudioError> {
        let mut task_index = 0;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task_index) }
            .map_err(|error| native_error("mmcss_enter", error))?;
        Ok(Self {
            handle: Some(handle),
        })
    }

    fn revert(&mut self) -> Result<(), AudioError> {
        let Some(handle) = self.handle.take() else {
            return Ok(());
        };
        unsafe { AvRevertMmThreadCharacteristics(handle) }
            .map_err(|error| native_error("mmcss_revert", error))
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

struct Event {
    handle: HANDLE,
}

impl Event {
    fn create() -> Result<Self, AudioError> {
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|error| native_error("create_wasapi_event", error))?;
        Ok(Self { handle })
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct RenderActivation {
    completed: SyncSender<()>,
}

#[allow(non_snake_case)]
impl IActivateAudioInterfaceCompletionHandler_Impl for RenderActivation_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.completed.try_send(());
        Ok(())
    }
}

fn activate_routed_output() -> windows::core::Result<IAudioClient> {
    let (completed, ready) = sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = RenderActivation { completed }.into();
    let path = unsafe { StringFromIID(&DEVINTERFACE_AUDIO_RENDER) }?;
    let operation =
        unsafe { ActivateAudioInterfaceAsync(PCWSTR(path.0), &IAudioClient::IID, None, &handler) };
    unsafe { CoTaskMemFree(Some(path.0.cast())) };
    let operation = operation?;
    ready
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| HRESULT::from_win32(ERROR_TIMEOUT.0))?;
    let mut status = HRESULT::default();
    let mut interface = None;
    unsafe { operation.GetActivateResult(&mut status, &mut interface) }?;
    status.ok()?;
    interface.ok_or(E_POINTER)?.cast()
}

struct WasapiOutput {
    render: Option<IAudioRenderClient>,
    client: IAudioClient,
    event: Event,
    buffer_frames: u32,
    started: bool,
}

impl WasapiOutput {
    fn open() -> Result<Self, AudioError> {
        let client = activate_routed_output()
            .map_err(|error| native_error("activate_routed_output", error))?;
        let mut default_period = 0_i64;
        unsafe { client.GetDevicePeriod(Some(&mut default_period), None) }
            .map_err(|error| native_error("get_device_period", error))?;
        if default_period <= 0 {
            return Err(AudioError::InvalidDevicePeriod);
        }
        let format = float32_format();
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                default_period,
                0,
                &format,
                None,
            )
        }
        .map_err(|error| native_error("initialize_shared_audio", error))?;
        let event = Event::create()?;
        unsafe { client.SetEventHandle(event.handle) }
            .map_err(|error| native_error("set_audio_event", error))?;
        let buffer_frames = unsafe { client.GetBufferSize() }
            .map_err(|error| native_error("get_buffer_size", error))?;
        if buffer_frames == 0 {
            return Err(AudioError::InvalidBufferSize);
        }
        let render = unsafe { client.GetService::<IAudioRenderClient>() }
            .map_err(|error| native_error("get_render_client", error))?;
        Ok(Self {
            render: Some(render),
            client,
            event,
            buffer_frames,
            started: false,
        })
    }

    fn start(&mut self) -> Result<(), AudioError> {
        unsafe { self.client.Start() }
            .map_err(|error| native_error("start_audio_client", error))?;
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        if self.started {
            unsafe { self.client.Stop() }
                .map_err(|error| native_error("stop_audio_client", error))?;
            self.started = false;
        }
        unsafe { self.client.Reset() }.map_err(|error| native_error("reset_audio_client", error))
    }

    fn write_available(
        &mut self,
        jitter: &mut JitterBuffer,
        scratch: &mut [[f32; 2]],
        gain: &StreamGain,
    ) -> Result<(), AudioError> {
        let padding = unsafe { self.client.GetCurrentPadding() }
            .map_err(|error| native_error("get_current_padding", error))?;
        let available = self
            .buffer_frames
            .checked_sub(padding)
            .ok_or(AudioError::InvalidBufferSize)?;
        if available == 0 {
            return Ok(());
        }
        let frame_count = usize::try_from(available).map_err(|_| AudioError::InvalidBufferSize)?;
        if frame_count > scratch.len() {
            return Err(AudioError::InvalidBufferSize);
        }
        let frames = &mut scratch[..frame_count];
        jitter.render(frames, Instant::now());
        gain.apply(frames);
        self.write(frames)
    }

    fn write(&mut self, frames: &[[f32; 2]]) -> Result<(), AudioError> {
        let frame_count = u32::try_from(frames.len()).map_err(|_| AudioError::InvalidBufferSize)?;
        let render = self.render.as_ref().ok_or(AudioError::WorkerExited)?;
        let destination = unsafe { render.GetBuffer(frame_count) }
            .map_err(|error| native_error("get_render_buffer", error))?;
        if destination.is_null() {
            let _ = unsafe { render.ReleaseBuffer(0, 0) };
            return Err(AudioError::Native {
                stage: "get_render_buffer",
                code: -1,
            });
        }
        unsafe {
            ptr::copy_nonoverlapping(
                frames.as_ptr().cast::<u8>(),
                destination,
                size_of_val(frames),
            )
        };
        unsafe { render.ReleaseBuffer(frame_count, 0) }
            .map_err(|error| native_error("release_render_buffer", error))
    }
}

impl Drop for WasapiOutput {
    fn drop(&mut self) {
        let _ = self.stop();
        self.render.take();
    }
}

fn float32_format() -> WAVEFORMATEX {
    let block_align = CHANNELS * BYTES_PER_SAMPLE;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: CHANNELS,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

fn native_error(stage: &'static str, error: windows::core::Error) -> AudioError {
    AudioError::Native {
        stage,
        code: error.code().0,
    }
}

fn last_error(stage: &'static str) -> AudioError {
    AudioError::Native {
        stage,
        code: HRESULT::from_win32(unsafe { GetLastError().0 }).0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::ISimpleAudioVolume;

    #[test]
    #[ignore = "requires an active Windows playback device"]
    fn routed_playback_keeps_windows_mixer_settings() {
        let _com = ComApartment::enter().unwrap();
        let mut output = WasapiOutput::open().unwrap();
        let session = unsafe { output.client.GetService::<ISimpleAudioVolume>() }.unwrap();
        let levels = || unsafe {
            (
                session.GetMasterVolume().unwrap(),
                session.GetMute().unwrap(),
            )
        };
        let original = levels();
        let gain = StreamGain::new(100);
        let mut silence = JitterBuffer::new(Arc::new(Stats::new()), 4);
        let mut scratch = vec![[0.0; 2]; output.buffer_frames as usize];
        output
            .write_available(&mut silence, &mut scratch, &gain)
            .unwrap();
        output.start().unwrap();
        for percent in [0, 40, 100] {
            gain.set_percent(percent);
            assert_eq!(
                unsafe { WaitForSingleObject(output.event.handle, 1000) },
                WAIT_OBJECT_0
            );
            output
                .write_available(&mut silence, &mut scratch, &gain)
                .unwrap();
            assert_eq!(levels(), original);
        }
        output.stop().unwrap();
    }
}
