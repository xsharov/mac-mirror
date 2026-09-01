use objc2_core_audio_types::{
    AudioStreamBasicDescription, kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};

use super::{CaptureError, SAMPLE_RATE};

#[derive(Clone, Copy)]
pub(super) enum BufferLayout {
    Interleaved,
    Planar,
}

pub(super) struct StreamFormat {
    pub layout: BufferLayout,
}

impl StreamFormat {
    pub(super) fn validate(description: AudioStreamBasicDescription) -> Result<Self, CaptureError> {
        if description.mFormatID != kAudioFormatLinearPCM {
            return Err(CaptureError::new("tap_format_not_linear_pcm", -10_001));
        }
        if description.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || description.mFormatFlags & kAudioFormatFlagIsPacked == 0
            || description.mFormatFlags & kAudioFormatFlagIsBigEndian != 0
        {
            return Err(CaptureError::new("tap_format_not_float32", -10_002));
        }
        if !description.mSampleRate.is_finite() || description.mSampleRate <= 0.0 {
            return Err(CaptureError::new("tap_sample_rate_invalid", -10_003));
        }
        if description.mChannelsPerFrame != 2 {
            return Err(CaptureError::new("tap_format_not_stereo", -10_004));
        }
        if description.mBitsPerChannel != 32 || description.mFramesPerPacket != 1 {
            return Err(CaptureError::new("tap_frame_shape_invalid", -10_005));
        }
        if (description.mSampleRate - f64::from(SAMPLE_RATE)).abs() > 0.5 {
            return Err(CaptureError::new("tap_sample_rate_unsupported", -10_015));
        }

        let layout = if description.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0 {
            if description.mBytesPerFrame != 4 || description.mBytesPerPacket != 4 {
                return Err(CaptureError::new("tap_frame_shape_invalid", -10_005));
            }
            BufferLayout::Planar
        } else {
            if description.mBytesPerFrame != 8 || description.mBytesPerPacket != 8 {
                return Err(CaptureError::new("tap_frame_shape_invalid", -10_005));
            }
            BufferLayout::Interleaved
        };

        Ok(Self { layout })
    }
}
