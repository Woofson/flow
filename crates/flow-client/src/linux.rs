//! What only Linux clients need.

pub use flow_platform_linux::{now, private_files::*, sound::Speaker};

/// Whether this client can play sound.
pub const SOUND: bool = true;

use std::sync::Arc;

use flow_core::input::Hands;
use flow_platform_linux::shortcuts;
use winit::window::Window;

use crate::{hold::Clock, say};

/// There is nothing to do before the first use of the graphics chip.
pub fn prepare() {}

/// Only needed on Windows.
pub fn refreshes(_window: isize) -> Option<Clock> {
    None
}

/// Gets the shortcuts that the desktop would keep for itself.
pub struct Shortcuts(Option<shortcuts::Shortcuts>);

impl Shortcuts {
    pub fn new(window: &Arc<Window>) -> Self {
        let desktop = shortcuts::Shortcuts::new(window);
        Self(
            desktop
                .inspect_err(|e| say(&format!("the desktop keeps its shortcuts: {e}")))
                .ok(),
        )
    }

    /// With the hands, they go to the host from now on.
    pub fn go_to(&mut self, hands: Option<&Arc<Hands>>) {
        if let Some(desktop) = &mut self.0 {
            // They come as ordinary keys then.
            desktop.take(hands.is_some());
        }
    }
}
