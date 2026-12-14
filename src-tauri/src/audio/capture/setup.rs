use std::ffi::CStr;
use std::mem::{MaybeUninit, size_of};
use std::ptr::{NonNull, null};

use objc2_core_audio::{
    AudioHardwareCreateAggregateDevice, AudioObjectGetPropertyData, AudioObjectID,
    AudioObjectPropertyAddress, kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey, kAudioHardwareNoError,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal, kAudioSubTapUIDKey,
    kAudioTapPropertyUID,
};
use objc2_core_audio_types::AudioStreamBasicDescription;
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType};

use super::CaptureError;

pub(super) fn create_aggregate(
    tap_uid: &CFString,
    aggregate_uid: &str,
    output: &mut AudioObjectID,
) -> Result<(), CaptureError> {
    let keys = [
        cstr_key(kAudioAggregateDeviceNameKey),
        cstr_key(kAudioAggregateDeviceUIDKey),
        cstr_key(kAudioAggregateDeviceTapListKey),
        cstr_key(kAudioAggregateDeviceIsPrivateKey),
    ];
    let name = CFString::from_str("Audio Mirror private aggregate");
    let uid = CFString::from_str(&format!("com.audiomirror.sender.{aggregate_uid}"));
    let tap_key = cstr_key(kAudioSubTapUIDKey);
    let tap = CFDictionary::<CFType, CFType>::from_slices(&[tap_key.as_ref()], &[tap_uid.as_ref()]);
    let taps = CFArray::<CFType>::from_objects(&[tap.as_ref()]);
    let dictionary = CFDictionary::<CFType, CFType>::from_slices(
        &[
            keys[0].as_ref(),
            keys[1].as_ref(),
            keys[2].as_ref(),
            keys[3].as_ref(),
        ],
        &[
            name.as_ref(),
            uid.as_ref(),
            taps.as_ref(),
            CFBoolean::new(true).as_ref(),
        ],
    );
    check("create_aggregate", unsafe {
        AudioHardwareCreateAggregateDevice(dictionary.as_opaque(), NonNull::from(output))
    })
}

pub(super) fn get_asbd(
    object: AudioObjectID,
    selector: u32,
    scope: u32,
) -> Result<AudioStreamBasicDescription, CaptureError> {
    let mut address = property_address(selector);
    address.mScope = scope;
    let mut size = size_of::<AudioStreamBasicDescription>() as u32;
    let mut value = MaybeUninit::<AudioStreamBasicDescription>::uninit();
    check("get_tap_format", unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&mut address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(value.as_mut_ptr().cast()),
        )
    })?;
    if size as usize != size_of::<AudioStreamBasicDescription>() {
        return Err(CaptureError::new("get_tap_format_size", -10_006));
    }
    Ok(unsafe { value.assume_init() })
}

pub(super) fn get_tap_uid(tap: AudioObjectID) -> Result<CFRetained<CFString>, CaptureError> {
    let mut address = property_address(kAudioTapPropertyUID);
    let mut size = size_of::<*const CFString>() as u32;
    let mut value: *const CFString = null();
    check("get_tap_uid", unsafe {
        AudioObjectGetPropertyData(
            tap,
            NonNull::from(&mut address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    })?;
    if size as usize != size_of::<*const CFString>() {
        return Err(CaptureError::new("get_tap_uid_size", -10_007));
    }
    let value = NonNull::new(value.cast_mut())
        .ok_or_else(|| CaptureError::new("get_tap_uid_null", -10_008))?;
    Ok(unsafe { CFRetained::from_raw(value) })
}

pub(super) fn check(operation: &'static str, status: i32) -> Result<(), CaptureError> {
    if status == kAudioHardwareNoError {
        Ok(())
    } else {
        Err(CaptureError::new(operation, status))
    }
}

fn property_address(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn cstr_key(value: &CStr) -> CFRetained<CFString> {
    CFString::from_str(value.to_str().expect("Core Audio key must be UTF-8"))
}
