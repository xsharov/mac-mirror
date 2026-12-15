pub(crate) mod channel;
#[cfg(any(windows, test))]
mod client;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod receiver;
#[cfg(test)]
mod tests;

#[cfg(windows)]
pub(super) use client::connect;
#[cfg(target_os = "macos")]
pub(crate) use macos::run;
