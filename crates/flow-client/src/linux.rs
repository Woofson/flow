//! What only Linux clients need.

pub use flow_platform_linux::{
    host_name, menu, now, private_files::*, sound::Speaker, system_details, tray::open_link,
    tray::tell,
};

/// What can decode video here.
pub const METHODS: &[Method] = &[Method::Vulkan, Method::Vaapi, Method::Software];

/// Not every desktop gives windows a title bar, and not every user wants one.
pub const TITLE_BARS: bool = true;

/// Whether this client can play sound.
pub const SOUND: bool = true;

use std::sync::Arc;

use flow_core::input::Hands;
use flow_decode::Method;
pub use flow_platform_linux::clipboard::{Clipboard, Rules};
use flow_platform_linux::{hyprland::Hyprland, shortcuts};
use flow_proto::clipboard::Copied;
use winit::{
    dpi::PhysicalSize,
    window::{Window, WindowAttributes},
};

use crate::{hold::Clock, say, window::no_clipboard};

/// Lets a program of ours go on without the terminal of this one.
pub fn keep_apart(command: &mut std::process::Command) {
    flow_platform_linux::tray::keep_apart(command);
}

/// Copies this text.
pub fn copy(_: &Window, text: &str) -> Result<(), Box<dyn std::error::Error>> {
    Ok(flow_platform_linux::clipboard::copy(text)?)
}

/// Watches what is copied here, until the result is dropped.
pub fn clipboard(
    rules: Rules,
    changed: impl FnMut(Option<Copied>) + Send + 'static,
) -> Result<Clipboard, Box<dyn std::error::Error>> {
    Ok(Clipboard::start(None, rules, changed, |e| {
        no_clipboard(&e)
    })?)
}

/// There is no terminal that belongs to this program alone.
pub fn leave_own_terminal() {}

/// Lets the desktop find the icon of this program for a window.
pub fn known_window(about: WindowAttributes) -> WindowAttributes {
    use winit::platform::wayland::WindowAttributesExtWayland;
    about.with_name("remote-client", "")
}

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

/// Whether the desktop is light.
pub fn is_light(_window: &Window) -> bool {
    flow_platform_linux::theme::is_light()
}
