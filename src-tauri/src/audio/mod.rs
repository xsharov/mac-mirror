#[cfg(windows)]
mod allowlist;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(windows)]
mod microphone;
#[cfg(windows)]
mod output;
#[cfg(windows)]
mod receiver;
#[cfg(target_os = "macos")]
mod sender;
#[cfg(target_os = "macos")]
mod virtual_input;

#[cfg(windows)]
pub use receiver::{ReceiverService, ReceiverSnapshot};
#[cfg(target_os = "macos")]
pub(crate) use sender::execute_playback;
#[cfg(target_os = "macos")]
pub use sender::{SenderService, SenderSnapshot};
