use audio_mirror_wire::microphone::{self, SAMPLES};
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectSetPropertyData, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyTranslatePIDToProcessObject,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::CFString;
use rtrb::{Consumer, Producer, RingBuffer};
use std::ffi::c_void;
use std::ptr::{NonNull, null};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const SYSTEM: u32 = kAudioObjectSystemObject as u32;

fn address(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn object(selector: u32, qualifier: *const c_void, length: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM,
            NonNull::from(&mut address(selector)),
            length,
            qualifier,
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size == 4 && value != 0).then_some(value)
}

pub(super) fn process() -> Option<u32> {
    let pid = std::process::id();
    object(
        kAudioHardwarePropertyTranslatePIDToProcessObject,
        (&raw const pid).cast(),
        4,
    )
}

fn default_input() -> Option<u32> {
    object(kAudioHardwarePropertyDefaultInputDevice, null(), 0)
}

fn set_input(mut device: u32) -> Result<(), String> {
    let status = unsafe {
        AudioObjectSetPropertyData(
            SYSTEM,
            NonNull::from(&mut address(kAudioHardwarePropertyDefaultInputDevice)),
            0,
            null(),
            4,
            NonNull::from(&mut device).cast(),
        )
    };
    check(status, "change the default input")
}

fn check(status: i32, action: &str) -> Result<(), String> {
    if status != 0 {
        return Err(format!("Could not {action} (Core Audio {status})."));
    }
    Ok(())
}

fn device_id(uid: &str) -> Option<u32> {
    let uid = CFString::from_str(uid);
    let ptr: *const CFString = &*uid;
    object(
        kAudioHardwarePropertyTranslateUIDToDevice,
        (&raw const ptr).cast(),
        size_of_val(&ptr) as u32,
    )
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SetupIssue {
    pub message: String,
    install: bool,
}

fn unavailable(installed: bool, other_edition: bool) -> SetupIssue {
    let message = if installed {
        "BlackHole 2ch is installed but macOS cannot see it. Restart this Mac, then check again."
    } else if other_edition {
        "A different BlackHole edition was found. Install BlackHole 2ch on this Mac and restart."
    } else {
        "BlackHole 2ch not detected. Install the 2ch driver on this Mac, finish the installer and restart."
    };
    SetupIssue {
        message: message.into(),
        install: !installed,
    }
}

pub(super) fn check_device() -> Result<u32, SetupIssue> {
    let id = device_id("BlackHole2ch_UID").ok_or_else(|| {
        let installed =
            std::path::Path::new("/Library/Audio/Plug-Ins/HAL/BlackHole2ch.driver").is_dir();
        let other_edition = ["BlackHole16ch_UID", "BlackHole64ch_UID"]
            .iter()
            .any(|uid| device_id(uid).is_some());
        unavailable(installed, other_edition)
    })?;
    if object(kAudioHardwarePropertyDefaultOutputDevice, null(), 0) == Some(id) {
        return Err(SetupIssue {
            message: "In System Settings → Sound → Output, choose speakers or headphones. Reserve BlackHole 2ch for the microphone.".into(),
            install: false,
        });
    }
    super::capture::validate_output(id).map_err(|message| SetupIssue {
        message,
        install: false,
    })?;
    Ok(id)
}

pub(super) fn device() -> Result<u32, String> {
    check_device().map_err(|issue| issue.message)
}

struct Playback {
    samples: Consumer<f32>,
    buffering: bool,
}

impl Playback {
    fn fill(&mut self, frames: &mut [[f32; 2]]) {
        if self.buffering && self.samples.slots() < 3 * SAMPLES {
            frames.fill([0.0; 2]);
            return;
        }
        self.buffering = false;
        for frame in frames {
            let value = self.samples.pop().unwrap_or_else(|_| {
                self.buffering = true;
                0.0
            });
            *frame = [value; 2];
        }
    }
}

struct Callback {
    playback: Mutex<Playback>,
    calls: AtomicU64,
}

unsafe extern "C-unwind" fn render(
    _: AudioObjectID,
    _: NonNull<AudioTimeStamp>,
    _: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    mut output: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    data: *mut c_void,
) -> i32 {
    let state = unsafe { &*data.cast::<Callback>() };
    let list = unsafe { output.as_mut() };
    if list.mNumberBuffers != 1 {
        return 0;
    }
    let buffer = &mut list.mBuffers[0];
    if buffer.mNumberChannels != 2 || buffer.mData.is_null() {
        return 0;
    }
    let frames = unsafe {
        std::slice::from_raw_parts_mut(
            buffer.mData.cast::<[f32; 2]>(),
            buffer.mDataByteSize as usize / 8,
        )
    };
    if let Ok(mut playback) = state.playback.try_lock() {
        playback.fill(frames);
        state.calls.fetch_add(1, Ordering::Relaxed);
    } else {
        frames.fill([0.0; 2]);
    }
    0
}

pub(super) struct VirtualInput {
    device: u32,
    previous: Option<u32>,
    io: AudioDeviceIOProcID,
    callback: Option<Box<Callback>>,
    samples: Producer<f32>,
    next: Option<u16>,
    last_call: (u64, Instant),
}

impl VirtualInput {
    pub(super) fn start() -> Result<Self, String> {
        let device = device()?;
        let (samples, consumer) = RingBuffer::new(10 * SAMPLES);
        let mut callback = Box::new(Callback {
            playback: Mutex::new(Playback {
                samples: consumer,
                buffering: true,
            }),
            calls: AtomicU64::new(0),
        });
        let mut io = None;
        check(
            unsafe {
                AudioDeviceCreateIOProcID(
                    device,
                    Some(render),
                    (&raw mut *callback).cast(),
                    NonNull::from(&mut io),
                )
            },
            "open BlackHole 2ch",
        )?;
        let input = Self {
            device,
            previous: None,
            io,
            callback: Some(callback),
            samples,
            next: None,
            last_call: (0, Instant::now()),
        };
        check(
            unsafe { AudioDeviceStart(device, io) },
            "start BlackHole 2ch",
        )?;
        Ok(input)
    }

    pub(super) fn push(
        &mut self,
        sequence: u16,
        samples: microphone::Samples,
    ) -> Result<(), String> {
        let calls = self
            .callback
            .as_ref()
            .unwrap()
            .calls
            .load(Ordering::Relaxed);
        if calls != self.last_call.0 {
            self.last_call = (calls, Instant::now());
        } else if self.last_call.1.elapsed() >= Duration::from_secs(1) {
            return Err("BlackHole 2ch stopped. Check Audio MIDI Setup.".into());
        }
        if self.previous.is_none() && calls > 0 {
            let previous = default_input().ok_or("Could not read the current Mac input.")?;
            if previous != self.device {
                set_input(self.device)?;
            }
            self.previous = Some(previous);
        }
        let gap = sequence.wrapping_sub(self.next.unwrap_or(sequence));
        if gap > i16::MAX as u16 {
            return Ok(());
        }
        self.next = Some(sequence.wrapping_add(1));
        if self.samples.slots() < SAMPLES {
            return Ok(());
        }
        let missing = (gap as usize)
            .min(2)
            .min(self.samples.slots() / SAMPLES - 1);
        for _ in 0..missing * SAMPLES {
            let _ = self.samples.push(0.);
        }
        for sample in samples {
            let _ = self.samples.push(f32::from(sample) / 32768.);
        }
        Ok(())
    }

    pub(super) fn restore(&mut self) -> Result<(), String> {
        if let Some(previous) = self.previous
            && previous != self.device
            && default_input() == Some(self.device)
        {
            set_input(previous)?;
        }
        self.previous = None;
        Ok(())
    }
}

impl Drop for VirtualInput {
    fn drop(&mut self) {
        let _ = self.restore();
        unsafe {
            AudioDeviceStop(self.device, self.io);
            if AudioDeviceDestroyIOProcID(self.device, self.io) != 0
                && let Some(state) = self.callback.take()
            {
                Box::leak(state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_distinguishes_a_pending_restart_from_a_missing_driver() {
        assert!(unavailable(false, false).install);
        assert!(unavailable(false, true).message.contains("different"));
        let restart = unavailable(true, false);
        assert!(!restart.install);
        assert!(restart.message.contains("Restart"));
    }

    #[test]
    fn mono_is_buffered_then_delivered_to_both_channels_with_silent_underrun() {
        let (mut producer, samples) = RingBuffer::new(SAMPLES * 4);
        let mut playback = Playback {
            samples,
            buffering: true,
        };
        let mut frames = [[1.; 2]; SAMPLES * 3 + 1];
        producer.push(0.5).unwrap();
        playback.fill(&mut frames);
        assert!(frames.iter().all(|frame| *frame == [0.; 2]));
        for _ in 1..3 * SAMPLES {
            producer.push(-0.25).unwrap();
        }
        playback.fill(&mut frames);
        assert_eq!(frames[0], [0.5; 2]);
        assert_eq!(frames[1], [-0.25; 2]);
        assert_eq!(frames[3 * SAMPLES], [0.; 2]);
        assert!(playback.buffering);
    }
}
