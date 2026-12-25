//! What only Windows clients need.

use flow_encode::nvidia::{Error, keep_awake};
pub use flow_platform_windows::{private_files::*, system::now};

use crate::say;

/// Has to be called before the first use of the graphics chip. Without this, video still
/// works, but NVIDIA cards may take longer for every picture.
pub fn prepare() {
    match keep_awake() {
        Ok(true) => say("told the NVIDIA driver not to save power while video is shown"),
        // Without the driver, there is no NVIDIA card.
        Ok(false) | Err(Error::Missing(_)) => {}
        Err(e) => say(&format!("the graphics card may save power: {e}")),
    }
}
