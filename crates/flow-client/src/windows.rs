//! What only Windows clients need.

use flow_encode::nvidia::{Error, Wish, ask_driver};
pub use flow_platform_windows::{private_files::*, system::now};

use crate::say;

/// Has to be called before the first use of the graphics chip. Without this, video still
/// works, but with NVIDIA cards, every picture may be visible later.
pub fn prepare() {
    match ask_driver(&[Wish::FullSpeed, Wish::ThroughDxgi]) {
        Ok(true) => say("told the NVIDIA driver to show video without delay"),
        // Without the driver, there is no NVIDIA card.
        Ok(false) | Err(Error::Missing(_)) => {}
        Err(e) => say(&format!("pictures may be visible later than needed: {e}")),
    }
}
