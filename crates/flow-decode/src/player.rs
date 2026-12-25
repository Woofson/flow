//! A window that shows video.

use std::sync::Arc;

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::{
    decoder::{Decoder, Method, Picture, Vulkan},
    error::Error,
    screen::Screen,
};

/// Any window that Vulkan can draw into.
pub trait Window: HasDisplayHandle + HasWindowHandle + Send + Sync {}

impl<T: HasDisplayHandle + HasWindowHandle + Send + Sync> Window for T {}

/// Decodes and draws, all on the thread that made it.
pub struct Player {
    decoder: Decoder,
    screen: Screen,
}

impl Player {
    /// Without a `method`, takes the one that suits the graphics chip. The window is
    /// black until the first picture.
    pub fn new(
        window: Arc<dyn Window>,
        size: (u32, u32),
        method: Option<Method>,
    ) -> Result<Self, Error> {
        let vulkan = Vulkan::new(window.as_ref(), method)?;
        let mut screen = Screen::new(&vulkan, window, size)?;
        let decoder = Decoder::new(vulkan)?;
        screen.show(None, size)?;
        Ok(Self { decoder, screen })
    }

    pub fn method(&self) -> Method {
        self.decoder.method()
    }

    /// The name of the graphics chip.
    pub fn chip(&self) -> &str {
        self.screen.chip()
    }

    /// Takes one whole frame. Frames have to come in order, without gaps, and start
    /// with a keyframe.
    ///
    /// If the graphics chip cannot decode this video, the processor does it from then on,
    /// and `method` changes. That starts with this frame, so it should be a keyframe.
    pub fn decode(&mut self, frame: &[u8]) -> Result<Option<Picture>, Error> {
        let result = self.decoder.decode(frame);
        if result.is_ok() || !self.decoder.is_refused() {
            return result;
        }
        self.decoder = self.decoder.on_processor()?;
        self.decoder.decode(frame)
    }

    /// Draws a picture into a window of this size and waits until the graphics chip is
    /// done. Returns false if the desktop did not take it, such as for a hidden window.
    pub fn show(&mut self, picture: &Picture, size: (u32, u32)) -> Result<bool, Error> {
        self.screen.show(Some(picture), size)
    }

    /// Makes a window of this size black, except for a notice.
    pub fn clear(&mut self, size: (u32, u32)) -> Result<bool, Error> {
        self.screen.show(None, size)
    }

    /// Changes the text that is on top of everything drawn from now on, in a window of
    /// this size.
    pub fn notice(&mut self, text: Option<&str>, size: (u32, u32)) -> Result<(), Error> {
        self.screen.notice(text, size)
    }
}
