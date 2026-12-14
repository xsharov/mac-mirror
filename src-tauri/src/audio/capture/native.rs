use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use objc2::AnyThread;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateProcessTap, AudioHardwareDestroyAggregateDevice,
    AudioHardwareDestroyProcessTap, AudioObjectID, CATapDescription, CATapMuteBehavior,
    kAudioObjectUnknown, kAudioTapPropertyFormat,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};
use rtrb::{Consumer, Producer, RingBuffer};

use super::format::{BufferLayout, StreamFormat};
use super::setup::{check, create_aggregate, get_asbd, get_tap_uid};
use super::{CaptureError, StereoFrame};

const CALLBACK_QUEUE_FRAMES: usize = 48_000;
const CALLBACK_QUIESCE_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) struct NativeCapture {
    pub(super) isolated: bool,
    tap: Option<AudioObjectID>,
    aggregate: Option<AudioObjectID>,
    io_proc: AudioDeviceIOProcID,
    rt_state: Option<Box<RtState>>,
    consumer: Consumer<StereoFrame>,
    started: bool,
}

impl NativeCapture {
    pub(super) fn start() -> Result<Self, CaptureError> {
        objc2::rc::autoreleasepool(|_| Self::start_in_pool())
    }

    fn start_in_pool() -> Result<Self, CaptureError> {
        let (producer, consumer) = RingBuffer::<StereoFrame>::new(CALLBACK_QUEUE_FRAMES);
        let process = super::super::virtual_input::process();
        let mut capture = Self {
            isolated: process.is_some(),
            tap: None,
            aggregate: None,
            io_proc: None,
            rt_state: None,
            consumer,
            started: false,
        };

        let excluded = match process {
            Some(id) => NSArray::from_retained_slice(&[NSNumber::new_u32(id)]),
            None => NSArray::<NSNumber>::new(),
        };
        let description = unsafe {
            CATapDescription::initStereoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &excluded,
            )
        };
        let uuid = NSUUID::new();
        let name = NSString::from_str("Audio Mirror system output");
        unsafe {
            description.setPrivate(true);
            description.setMuteBehavior(CATapMuteBehavior::Unmuted);
            description.setName(&name);
            description.setUUID(&uuid);
        }

        let mut tap = kAudioObjectUnknown;
        let create_tap_result = check("create_process_tap", unsafe {
            AudioHardwareCreateProcessTap(Some(&description), &mut tap)
        });
        capture.tap = (tap != kAudioObjectUnknown).then_some(tap);
        create_tap_result?;

        let asbd = get_asbd(
            tap,
            kAudioTapPropertyFormat,
            objc2_core_audio::kAudioObjectPropertyScopeGlobal,
        )?;
        let format = StreamFormat::validate(asbd)?;
        let tap_uid = get_tap_uid(tap)?;
        let mut aggregate = kAudioObjectUnknown;
        let create_aggregate_result = create_aggregate(&tap_uid, &uuid.to_string(), &mut aggregate);
        capture.aggregate = (aggregate != kAudioObjectUnknown).then_some(aggregate);
        create_aggregate_result?;

        capture.rt_state = Some(Box::new(RtState {
            producer: UnsafeCell::new(producer),
            layout: format.layout,
            active: AtomicBool::new(false),
            inflight: AtomicU32::new(0),
        }));
        let state = capture.rt_state.as_mut().expect("RT state must exist");
        check("create_io_proc", unsafe {
            AudioDeviceCreateIOProcID(
                aggregate,
                Some(audio_io_proc),
                (&mut **state as *mut RtState).cast(),
                NonNull::from(&mut capture.io_proc),
            )
        })?;
        if capture.io_proc.is_none() {
            return Err(CaptureError::new("create_io_proc_null", -10_009));
        }

        state.active.store(true, Ordering::Release);
        check("start_audio_device", unsafe {
            AudioDeviceStart(aggregate, capture.io_proc)
        })?;
        capture.started = true;
        Ok(capture)
    }

    pub(super) fn drain_into(&mut self, mut sink: impl FnMut(StereoFrame)) -> usize {
        let mut drained = 0;
        while let Ok(frame) = self.consumer.pop() {
            sink(frame);
            drained += 1;
        }
        drained
    }

    pub(super) fn stop(&mut self) -> Result<(), CaptureError> {
        let mut first_error = None;
        if let Some(state) = self.rt_state.as_ref() {
            state.active.store(false, Ordering::Release);
        }
        if self.started
            && let (Some(aggregate), Some(io_proc)) = (self.aggregate, self.io_proc)
        {
            let result = check("stop_audio_device", unsafe {
                AudioDeviceStop(aggregate, Some(io_proc))
            });
            if result.is_ok() {
                self.started = false;
            }
            record_error(&mut first_error, result);
        }
        if let (Some(aggregate), Some(io_proc)) = (self.aggregate, self.io_proc) {
            let result = check("destroy_io_proc", unsafe {
                AudioDeviceDestroyIOProcID(aggregate, Some(io_proc))
            });
            if result.is_ok() {
                self.io_proc = None;
                self.started = false;
            }
            record_error(&mut first_error, result);
        }
        if self.io_proc.is_none() && self.wait_for_quiescence() {
            self.rt_state = None;
            if let Some(aggregate) = self.aggregate {
                let result = check("destroy_aggregate", unsafe {
                    AudioHardwareDestroyAggregateDevice(aggregate)
                });
                if result.is_ok() {
                    self.aggregate = None;
                }
                record_error(&mut first_error, result);
            }
            if self.aggregate.is_none()
                && let Some(tap) = self.tap
            {
                let result = check("destroy_process_tap", unsafe {
                    AudioHardwareDestroyProcessTap(tap)
                });
                if result.is_ok() {
                    self.tap = None;
                }
                record_error(&mut first_error, result);
            }
        } else if self.io_proc.is_none() {
            record_error(
                &mut first_error,
                Err(CaptureError::new("callback_quiescence", -10_010)),
            );
        }
        first_error.map_or(Ok(()), Err)
    }

    fn wait_for_quiescence(&self) -> bool {
        let deadline = Instant::now() + CALLBACK_QUIESCE_TIMEOUT;
        while self
            .rt_state
            .as_ref()
            .is_some_and(|state| state.inflight.load(Ordering::Acquire) != 0)
        {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_micros(100));
        }
        true
    }
}

impl Drop for NativeCapture {
    fn drop(&mut self) {
        let _ = self.stop();
        if let Some(state) = self.rt_state.take() {
            let _ = Box::leak(state);
        }
    }
}

fn record_error(slot: &mut Option<CaptureError>, result: Result<(), CaptureError>) {
    if slot.is_none()
        && let Err(error) = result
    {
        *slot = Some(error);
    }
}

struct RtState {
    producer: UnsafeCell<Producer<StereoFrame>>,
    layout: BufferLayout,
    active: AtomicBool,
    inflight: AtomicU32,
}

unsafe extern "C-unwind" fn audio_io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client_data: *mut c_void,
) -> i32 {
    let Some(state) = (unsafe { client_data.cast::<RtState>().as_ref() }) else {
        return 0;
    };
    let previous = state.inflight.fetch_add(1, Ordering::AcqRel);
    let _guard = CallbackGuard(&state.inflight);
    if previous != 0 || !state.active.load(Ordering::Acquire) {
        return 0;
    }
    let list = unsafe { input.as_ref() };
    match state.layout {
        BufferLayout::Interleaved => unsafe { copy_interleaved(state, list) },
        BufferLayout::Planar => unsafe { copy_planar(state, list) },
    }
    0
}

struct CallbackGuard<'a>(&'a AtomicU32);

impl Drop for CallbackGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

unsafe fn copy_interleaved(state: &RtState, list: &AudioBufferList) {
    if list.mNumberBuffers != 1 {
        return;
    }
    let buffer = &list.mBuffers[0];
    if buffer.mNumberChannels != 2
        || buffer.mData.is_null()
        || !buffer.mDataByteSize.is_multiple_of(8)
    {
        return;
    }
    let frames = buffer.mDataByteSize as usize / 8;
    let data = buffer.mData.cast::<f32>();
    for frame in 0..frames {
        let left = unsafe { data.add(frame * 2).read() };
        let right = unsafe { data.add(frame * 2 + 1).read() };
        push_frame(state, left, right);
    }
}

unsafe fn copy_planar(state: &RtState, list: &AudioBufferList) {
    if list.mNumberBuffers != 2 {
        return;
    }
    let buffers = list.mBuffers.as_ptr();
    let left = unsafe { &*buffers };
    let right = unsafe { &*buffers.add(1) };
    if !valid_planar_buffer(left)
        || !valid_planar_buffer(right)
        || left.mDataByteSize != right.mDataByteSize
    {
        return;
    }
    let frames = left.mDataByteSize as usize / 4;
    let left_data = left.mData.cast::<f32>();
    let right_data = right.mData.cast::<f32>();
    for frame in 0..frames {
        let left = unsafe { left_data.add(frame).read() };
        let right = unsafe { right_data.add(frame).read() };
        push_frame(state, left, right);
    }
}

fn valid_planar_buffer(buffer: &AudioBuffer) -> bool {
    buffer.mNumberChannels == 1 && !buffer.mData.is_null() && buffer.mDataByteSize.is_multiple_of(4)
}

fn push_frame(state: &RtState, left: f32, right: f32) {
    let frame = [finite_or_silence(left), finite_or_silence(right)];
    let producer = unsafe { &mut *state.producer.get() };
    let _ = producer.push(frame);
}

fn finite_or_silence(sample: f32) -> f32 {
    if sample.is_finite() { sample } else { 0.0 }
}
