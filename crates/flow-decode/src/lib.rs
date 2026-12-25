//! Decodes video on the graphics chip and draws it into a window, without copying
//! pictures through normal memory. FFmpeg decodes and Vulkan draws, see
//! `docs/adr/0003-client-decoding.md`. Only for Linux so far, and empty elsewhere.

#[cfg(target_os = "linux")]
mod canvas;
mod colour;
#[cfg(target_os = "linux")]
mod decoder;
#[cfg(target_os = "linux")]
mod error;
#[cfg(target_os = "linux")]
mod look;
#[cfg(target_os = "linux")]
mod player;
#[cfg(target_os = "linux")]
mod screen;
#[cfg(target_os = "linux")]
mod upload;

#[cfg(target_os = "linux")]
pub use decoder::{Fed, Feeder, Method, Picture};
#[cfg(target_os = "linux")]
pub use error::Error;
#[cfg(target_os = "linux")]
pub use look::{Artist, Card, Kind, Notice, Row, Scene, Stats, Toast, Tone};
#[cfg(target_os = "linux")]
pub use player::{Player, Window};
