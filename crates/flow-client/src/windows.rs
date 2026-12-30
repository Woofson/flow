//! What only Windows clients need.

use std::sync::Arc;

use flow_core::input::Hands;
use flow_core::place::Place;
use flow_encode::nvidia::{Error, Wish, ask_driver};
use flow_platform_windows::{area, refresh::Refreshes, shortcuts};
pub use flow_platform_windows::{private_files::*, sound::Speaker, system::host_name, system::now};
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};

use crate::{
    hold::{Clock, Refresh},
    say,
};

/// Whether this client can play sound.
pub const SOUND: bool = true;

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

/// Gives the window the size of a picture, as far as there is room.
pub fn fit(window: &Window, picture: (u32, u32)) {
    window.set_fullscreen(None);
    window.set_maximized(false);
    let handle = window.window_handle().map(|handle| handle.as_raw());
    let free = match handle {
        Ok(RawWindowHandle::Win32(handle)) => area::free(handle.hwnd.get()),
        _ => None,
    };
    let (outer, inner) = (window.outer_size(), window.inner_size());
    let small = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
    let frame = (
        small(outer.width.saturating_sub(inner.width)),
        small(outer.height.saturating_sub(inner.height)),
    );
    let (Some(free), Ok(at)) = (free, window.outer_position()) else {
        let _ = window.request_inner_size(PhysicalSize::new(picture.0, picture.1));
        return;
    };
    let now = Place {
        x: at.x,
        y: at.y,
        width: small(outer.width),
        height: small(outer.height),
    };
    let new = now.around(picture, frame, free);
    let size = PhysicalSize::new(new.width - frame.0, new.height - frame.1);
    let _ = window.request_inner_size(size);
    window.set_outer_position(PhysicalPosition::new(new.x, new.y));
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
