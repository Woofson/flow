//! What only Linux clients need.

pub use flow_platform_linux::{host_name, now, private_files::*, sound::Speaker};

/// Whether this client can play sound.
pub const SOUND: bool = true;

use std::sync::Arc;

use flow_core::input::Hands;
use flow_platform_linux::{hyprland::Hyprland, shortcuts};
use winit::{dpi::PhysicalSize, window::Window};

use crate::{hold::Clock, say};

/// There is nothing to do before the first use of the graphics chip.
pub fn prepare() {}

/// Only needed on Windows.
pub fn refreshes(_window: isize) -> Option<Clock> {
    None
}

/// Gives the window the size of a picture, as far as there is room.
pub fn fit(window: &Window, picture: (u32, u32)) {
    // It decides about most sizes itself, so it has to be asked in its own way.
    let result = Hyprland::from_env().and_then(|h| h.fit_window(std::process::id(), picture));
    let Err(e) = result else { return };
    say(&format!("asking the desktop for the size: {e}"));
    window.set_fullscreen(None);
    window.set_maximized(false);
    let _ = window.request_inner_size(PhysicalSize::new(picture.0, picture.1));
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
