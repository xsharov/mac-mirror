use crate::diagnostics;

#[cfg(windows)]
pub(super) fn configure_engine() {
    use windows::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess,
        GetPriorityClass, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, SetPriorityClass,
    };
    let process = unsafe { GetCurrentProcess() };
    let class = unsafe { GetPriorityClass(process) };
    if [
        NORMAL_PRIORITY_CLASS.0,
        BELOW_NORMAL_PRIORITY_CLASS.0,
        IDLE_PRIORITY_CLASS.0,
    ]
    .contains(&class)
        && let Err(error) = unsafe { SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS) }
    {
        log::warn!("could not raise input process priority: {error}");
    }
    diagnostics::event(
        "input.priority",
        serde_json::json!({
            "worker": "engine",
            "process_class": unsafe { GetPriorityClass(process) },
            "thread_priority": raise_current_thread(),
        }),
    );
}

#[cfg(windows)]
fn raise_current_thread() -> i32 {
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    let thread = unsafe { GetCurrentThread() };
    if unsafe { GetThreadPriority(thread) } < THREAD_PRIORITY_ABOVE_NORMAL.0
        && let Err(error) = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) }
    {
        log::warn!("could not raise input thread priority: {error}");
    }
    unsafe { GetThreadPriority(thread) }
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

    #[test]
    fn input_priority_is_applied_to_an_isolated_worker() {
        let priority = std::thread::spawn(raise_current_thread).join().unwrap();
        #[cfg(windows)]
        assert_eq!(
            priority,
            windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL.0
        );
        #[cfg(target_os = "macos")]
        assert_eq!(priority, QOS_CLASS_USER_INTERACTIVE);
    }
}
