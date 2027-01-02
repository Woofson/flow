//! Video encoders for HEVC: NVENC on Linux and Windows, and for the cards of others VA-API on
//! Linux and AMF on Windows.

#[cfg(windows)]
pub mod amf;
#[cfg(any(target_os = "linux", windows))]
pub mod card;
#[cfg(windows)]
mod input;
#[cfg(any(target_os = "linux", windows))]
pub mod nvidia;
#[cfg(target_os = "linux")]
pub mod vaapi;
