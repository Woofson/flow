//! What only Linux clients need.

pub use flow_platform_linux::{now, private_files::*};

use crate::hold::Clock;

/// There is nothing to do before the first use of the graphics chip.
pub fn prepare() {}

/// Only needed on Windows.
pub fn refreshes(_window: isize) -> Option<Clock> {
    None
}
