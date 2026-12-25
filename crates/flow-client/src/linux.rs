//! What only Linux clients need.

pub use flow_platform_linux::{now, private_files::*};

/// There is nothing to do before the first use of the graphics chip.
pub fn prepare() {}
