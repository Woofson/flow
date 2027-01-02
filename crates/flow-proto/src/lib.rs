//! The messages of Remote Flow. This crate only turns values into bytes and back: it
//! does not touch the network, the clock or the operating system.
//!
//! All numbers are big-endian. Everything that is parsed here comes from the network
//! and is untrusted, so every length is checked against a limit first.

pub mod assemble;
pub mod clipboard;
pub mod control;
mod error;
pub mod input;
pub mod link;
mod read;
pub mod sound;
pub mod video;

pub use error::Error;
