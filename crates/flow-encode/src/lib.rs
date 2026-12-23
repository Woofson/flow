//! Video encoders. For now: HEVC with NVENC on Linux.

#[cfg(target_os = "linux")]
pub mod nvidia;
