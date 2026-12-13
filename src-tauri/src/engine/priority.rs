use crate::diagnostics;

#[cfg(windows)]
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetPriorityClass, GetProcessIdOfThread,
        GetThreadPriority, HIGH_PRIORITY_CLASS, OpenThread, REALTIME_PRIORITY_CLASS,
        SetPriorityClass, SetThreadInformation, SetThreadPriority,
        THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_HIGHEST, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_INFORMATION, ThreadPowerThrottling,
    },
    UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId},
};

#[cfg(windows)]
pub(super) fn configure_engine() {
    let process = unsafe { GetCurrentProcess() };
    let class = unsafe { GetPriorityClass(process) };
    if class != HIGH_PRIORITY_CLASS.0
        && class != REALTIME_PRIORITY_CLASS.0
        && let Err(error) = unsafe { SetPriorityClass(process, HIGH_PRIORITY_CLASS) }
    {
        log::warn!("could not raise input process priority: {error}");
    }
    configure_thread(unsafe { GetCurrentThread() }, "engine");
}

#[cfg(windows)]
pub(super) fn configure_listener() {
    configure_thread(unsafe { GetCurrentThread() }, "media");
}

#[cfg(windows)]
pub(super) fn configure_capture() -> bool {
    use windows::core::{PCWSTR, w};
    let mut previous = None;
    while let Ok(window) = unsafe {
        FindWindowExW(
            None,
            previous,
            w!("lan-mouse-message-window-class"),
            PCWSTR::null(),
        )
    } {
        previous = Some(window);
        let mut owner = 0;
        let tid = unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
        if tid == 0 || owner != std::process::id() {
            continue;
        }
        let Ok(thread) = (unsafe {
            OpenThread(
                THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
                false,
                tid,
            )
        }) else {
            continue;
        };
        let configured = unsafe { GetProcessIdOfThread(thread) } == std::process::id()
            && priority_ready(configure_thread(thread, "capture"));
        let _ = unsafe { CloseHandle(thread) };
        if configured {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn priority_ready(priority: i32) -> bool {
    priority == THREAD_PRIORITY_HIGHEST.0
        || priority == windows::Win32::System::Threading::THREAD_PRIORITY_TIME_CRITICAL.0
}

#[cfg(windows)]
fn configure_thread(thread: HANDLE, worker: &str) -> i32 {
    if !priority_ready(unsafe { GetThreadPriority(thread) })
        && let Err(error) = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_HIGHEST) }
    {
        log::warn!("could not raise {worker} thread priority: {error}");
    }
    let power = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    let high_qos = unsafe {
        SetThreadInformation(
            thread,
            ThreadPowerThrottling,
            std::ptr::from_ref(&power).cast(),
            std::mem::size_of_val(&power) as u32,
        )
    };
    if let Err(error) = &high_qos {
        log::warn!("could not request high QoS for {worker}: {error}");
    }
    let priority = unsafe { GetThreadPriority(thread) };
    diagnostics::event(
        "input.priority",
        serde_json::json!({
            "worker": worker,
            "process_class": unsafe { GetPriorityClass(GetCurrentProcess()) },
            "thread_priority": priority,
            "high_qos": high_qos.is_ok(),
        }),
    );
    priority
}

#[cfg(target_os = "macos")]
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

#[cfg(target_os = "macos")]
pub(super) fn configure_engine() {
    configure_interactive("engine");
}

#[cfg(target_os = "macos")]
pub(super) fn configure_interactive(worker: &str) {
    let qos = raise_current_thread();
    diagnostics::event(
        "input.priority",
        serde_json::json!({
            "worker": worker,
            "qos_class": qos,
        }),
    );
}

#[cfg(target_os = "macos")]
fn raise_current_thread() -> u32 {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
        fn qos_class_self() -> u32;
    }
    let status = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
    if status != 0 {
        log::warn!(
            "could not raise input thread QoS: {}",
            std::io::Error::from_raw_os_error(status)
        );
    }
    unsafe { qos_class_self() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn capture_requires_a_verified_priority_and_rejects_failed_queries() {
        assert!(priority_ready(THREAD_PRIORITY_HIGHEST.0));
        assert!(!priority_ready(0));
        assert!(!priority_ready(i32::MAX));
    }

    #[test]
    fn input_priority_is_applied_to_an_isolated_worker() {
        #[cfg(windows)]
        let priority =
            std::thread::spawn(|| configure_thread(unsafe { GetCurrentThread() }, "test"))
                .join()
                .unwrap();
        #[cfg(target_os = "macos")]
        let priority = std::thread::spawn(raise_current_thread).join().unwrap();
        #[cfg(windows)]
        assert_eq!(
            priority,
            windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST.0
        );
        #[cfg(target_os = "macos")]
        assert_eq!(priority, QOS_CLASS_USER_INTERACTIVE);
    }
}
