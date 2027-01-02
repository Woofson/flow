//! Video encoders for HEVC: NVENC on Linux and Windows, and VA-API on Linux for the cards
//! of others.

#[cfg(target_os = "linux")]
pub mod card;
#[cfg(any(target_os = "linux", windows))]
pub mod nvidia;
#[cfg(target_os = "linux")]
pub mod vaapi;
