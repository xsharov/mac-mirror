use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

const INPUT_OPTIONS: NSActivityOptions = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep
    .union(NSActivityOptions::LatencyCritical);

#[must_use]
pub(super) struct InputActivity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl InputActivity {
    pub(super) fn begin() -> Self {
        autoreleasepool(|_| {
            let reason = NSString::from_str("Mac Mirror remote input");
            Self(
                NSProcessInfo::processInfo()
                    .beginActivityWithOptions_reason(INPUT_OPTIONS, &reason),
            )
        })
    }
}

impl Drop for InputActivity {
    fn drop(&mut self) {
        autoreleasepool(|_| unsafe {
            NSProcessInfo::processInfo().endActivity(&self.0);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_input_requests_low_latency_without_preventing_idle_sleep() {
        assert!(INPUT_OPTIONS.contains(NSActivityOptions::LatencyCritical));
        assert!(INPUT_OPTIONS.contains(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep));
        assert!(!INPUT_OPTIONS.intersects(
            NSActivityOptions::IdleSystemSleepDisabled
                | NSActivityOptions::IdleDisplaySleepDisabled
        ));
    }

    #[test]
    fn activity_can_end_and_restart_on_an_input_worker() {
        std::thread::spawn(|| {
            drop(InputActivity::begin());
            drop(InputActivity::begin());
        })
        .join()
        .unwrap();
    }
}
