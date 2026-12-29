//! Linux implementations of the platform traits. Empty on other systems.
#![cfg(target_os = "linux")]

pub mod awake;
pub mod capture;
pub mod controls;
mod grip;
pub mod guard;
pub mod headless;
pub mod hyprland;
pub mod lock;
pub mod main_screen;
pub mod menu;
pub mod pointer;
pub mod private_files;
/// Only for programs with a window.
#[cfg(feature = "window")]
#[allow(unsafe_code, reason = "windows are handed over as pointers")]
pub mod shortcuts;
pub mod sound;
pub mod test_picture;
pub mod tray;
mod wayland;

/// The current time on the clock that all frame timestamps use.
pub fn now() -> std::time::Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// The name of this computer.
pub fn host_name() -> String {
    let about = rustix::system::uname();
    about.nodename().to_string_lossy().into_owned()
}
