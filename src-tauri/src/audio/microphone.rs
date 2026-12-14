use audio_mirror_wire::SAMPLE_RATE;
use audio_mirror_wire::microphone::{SAMPLES, Samples};
use std::thread;
use std::time::Duration;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub(super) fn capture(
    mut send: impl FnMut(Option<&Samples>) -> Result<bool, String>,
) -> Result<(), String> {
    if !send(None)? {
        return Ok(());
    }
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(native_error)?;
    let _com = Apartment;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(native_error)?;
    let endpoint =
        unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }.map_err(native_error)?;
    let client: IAudioClient =
        unsafe { endpoint.Activate(CLSCTX_ALL, None) }.map_err(native_error)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            500_000,
            0,
            &format,
            None,
        )
    }
    .map_err(native_error)?;
    let input: IAudioCaptureClient = unsafe { client.GetService() }.map_err(native_error)?;
    if !send(None)? {
        return Ok(());
    }
    unsafe { client.Start() }.map_err(native_error)?;
    let result = pump(&input, send);
    let stopped = unsafe { client.Stop() }.map_err(native_error);
    result.and(stopped)
}

fn pump(
    input: &IAudioCaptureClient,
    mut send: impl FnMut(Option<&Samples>) -> Result<bool, String>,
) -> Result<(), String> {
    let mut block = [0; SAMPLES];
    let mut filled = 0;
    let mut pending = Vec::with_capacity(SAMPLES * 5);
    while send(None)? {
        if unsafe { input.GetNextPacketSize() }.map_err(native_error)? == 0 {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        let mut data = std::ptr::null_mut();
        let mut frames = 0;
        let mut flags = 0;
        unsafe { input.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
            .map_err(native_error)?;
        pending.clear();
        if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
            pending.resize(frames as usize, 0);
        } else {
            pending.extend_from_slice(unsafe {
                std::slice::from_raw_parts(data.cast::<i16>(), frames as usize)
            });
        }
        unsafe { input.ReleaseBuffer(frames) }.map_err(native_error)?;
        for &sample in &pending {
            block[filled] = sample;
            filled += 1;
            if filled == SAMPLES {
                if !send(Some(&block))? {
                    return Ok(());
                }
                filled = 0;
            }
        }
    }
    Ok(())
}

fn native_error(error: windows::core::Error) -> String {
    format!("Check the default Windows microphone and desktop microphone access. {error}")
}
