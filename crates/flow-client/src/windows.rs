//! What only Windows clients need.

use std::sync::Arc;

use flow_core::{input::Hands, sound::Player};
use flow_encode::nvidia::{Error, Wish, ask_driver};
pub use flow_platform_windows::{private_files::*, system::now};
use flow_platform_windows::{refresh::Refreshes, shortcuts};
use winit::window::Window;

use crate::{
    hold::{Clock, Refresh},
    say,
};

/// Whether this client can play sound.
pub const SOUND: bool = false;

/// Not made yet.
pub struct Speaker;

impl Speaker {
    pub fn start(_: Arc<Player>, _: impl FnOnce(std::io::Error)) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    pub fn missed(&self) -> u64 {
        0
    }
}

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

/// Tells when the screen with this window is refreshed.
pub fn refreshes(window: isize) -> Option<Clock> {
    let refreshes = Refreshes::new(window);
    Some(Box::new(move |now| {
        let (next, every) = refreshes.next(now)?;
        Some(Refresh { next, every })
    }))
}

/// Catches the shortcuts that Windows would keep for itself.
pub struct Shortcuts(Option<shortcuts::Shortcuts>);

impl Shortcuts {
    pub fn new(_window: &Arc<Window>) -> Self {
        Self(None)
    }

    /// With the hands, they go to the host from now on.
    pub fn go_to(&mut self, hands: Option<&Arc<Hands>>) {
        match hands {
            None => self.0 = None,
            Some(_) if self.0.is_some() => {}
            Some(hands) => {
                let hands = hands.clone();
                let caught = shortcuts::Shortcuts::catch(move |key, down| hands.key(key, down));
                self.0 = caught
                    .inspect_err(|e| say(&format!("Windows keeps its shortcuts: {e}")))
                    .ok();
            }
        }
    }
}
