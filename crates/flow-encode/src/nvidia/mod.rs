//! NVENC, the encoder in NVIDIA cards. The session is the same everywhere; how an
//! image gets into it differs between Linux and Windows.
//!
//! The driver libraries are loaded when an encoder is created. Programs that use
//! this crate therefore start on machines without an NVIDIA card too.

#[cfg(target_os = "linux")]
mod cuda;
#[allow(warnings, clippy::all, clippy::undocumented_unsafe_blocks)]
#[rustfmt::skip]
mod ffi;
#[cfg(target_os = "linux")]
mod gl;
#[cfg(target_os = "linux")]
mod linux;
mod session;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::NvencEncoder;
#[cfg(windows)]
pub use settings::{Wish, ask_driver};
#[cfg(windows)]
pub use windows::NvencEncoder;

use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// A driver library or a function in it is missing.
    Missing(String),
    /// The NVIDIA driver is too old for the encoder interface we use.
    OldDriver,
    Egl(&'static str, i32),
    OpenGl(&'static str, u32),
    Cuda(&'static str, String),
    Direct3d(&'static str, String),
    Nvenc(&'static str, String),
    /// The settings of the driver on Windows.
    Settings(&'static str, String),
    /// The image does not fit the encoder's settings.
    WrongImage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(what) => write!(f, "NVIDIA driver part missing: {what}"),
            Self::OldDriver => f.write_str("NVENC needs NVIDIA driver 550 or newer"),
            Self::Egl(what, code) => write!(f, "EGL could not {what}: error {code:#x}"),
            Self::OpenGl(what, code) => write!(f, "OpenGL could not {what}: error {code:#x}"),
            Self::Cuda(what, why) => write!(f, "CUDA could not {what}: {why}"),
            Self::Direct3d(what, why) => write!(f, "Direct3D could not {what}: {why}"),
            Self::Nvenc(what, why) => write!(f, "NVENC could not {what}: {why}"),
            Self::Settings(what, why) => write!(f, "the NVIDIA driver could not {what}: {why}"),
            Self::WrongImage(why) => write!(f, "cannot encode this image: {why}"),
        }
    }
}

impl std::error::Error for Error {}
