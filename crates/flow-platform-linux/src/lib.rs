//! Linux implementations of the platform traits. Empty on other systems.
#![cfg(target_os = "linux")]

pub mod capture;
pub mod guard;
pub mod headless;
pub mod hyprland;
pub mod private_files;
pub mod test_picture;
mod wayland;

/// The current time on the clock that all frame timestamps use.
pub fn now() -> std::time::Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}
