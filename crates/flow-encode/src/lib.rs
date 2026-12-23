//! Video encoders. For now: HEVC with NVENC, on Linux and Windows.

#[cfg(any(target_os = "linux", windows))]
pub mod nvidia;
