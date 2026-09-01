use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::time::Instant;

use windows::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, eConsole, eRender,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::core::{PCWSTR, w};

use super::jitter::JitterBuffer;
use super::{AudioError, CHANNELS, OutputVolume, Packet, SAMPLE_RATE, Stats};

const WAIT_MILLISECONDS: u32 = 20;
const BYTES_PER_SAMPLE: u16 = 4;
const MAX_BUFFER_FRAMES: usize = 48_000;

pub(crate) fn run(
    packets: Receiver<Packet>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    ready: SyncSender<Result<(), AudioError>>,
    target_packets: usize,
    volume: OutputVolume,
) -> Result<(), AudioError> {
    let result = run_inner(packets, stats, stop, &ready, target_packets, &volume);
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
    volume: &OutputVolume,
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
    output.write_available(&mut jitter, &mut scratch, volume)?;
    output.start()?;
    ready.send(Ok(())).map_err(|_| AudioError::WorkerExited)?;
    let worker_result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        let wait = unsafe { WaitForSingleObject(output.event.handle, WAIT_MILLISECONDS) };
        drain_packets(&packets, &mut jitter);
        if wait == WAIT_OBJECT_0 {
            if let Err(error) = output.write_available(&mut jitter, &mut scratch, volume) {
                break Err(error);
            }
            continue;
        }
        if wait == WAIT_TIMEOUT {
            if let Err(error) = output.write_available(&mut jitter, &mut scratch, volume) {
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

struct WasapiOutput {
    render: Option<IAudioRenderClient>,
    client: IAudioClient,
    event: Event,
    buffer_frames: u32,
    started: bool,
}

impl WasapiOutput {
    fn open() -> Result<Self, AudioError> {
        let enumerator: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                .map_err(|error| native_error("create_device_enumerator", error))?;
        let endpoint = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(|error| native_error("get_default_output", error))?;
        let client: IAudioClient = unsafe { endpoint.Activate(CLSCTX_ALL, None) }
            .map_err(|error| native_error("activate_audio_client", error))?;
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
        volume: &OutputVolume,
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
        jitter.render(&mut scratch[..frame_count], Instant::now());
        self.write(&scratch[..frame_count], volume.gain())
    }

    fn write(&mut self, frames: &[[f32; 2]], gain: f32) -> Result<(), AudioError> {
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
        let sample_count = frames
            .len()
            .checked_mul(usize::from(CHANNELS))
            .ok_or(AudioError::InvalidBufferSize)?;
        let output = unsafe { slice::from_raw_parts_mut(destination.cast::<f32>(), sample_count) };
        for (source, destination) in frames.iter().zip(output.chunks_exact_mut(2)) {
            destination[0] = source[0] * gain;
            destination[1] = source[1] * gain;
        }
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
        code: windows::core::HRESULT::from_win32(unsafe { GetLastError().0 }).0,
    }
}
