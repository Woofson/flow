//! A window that shows video.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

use crate::{
    decoder::{Decoder, Fed, Feeder, Method, Picture, Vulkan},
    error::Error,
    look::Scene,
    screen::Screen,
};

/// Any window that Vulkan can draw into.
pub trait Window: HasDisplayHandle + HasWindowHandle + Send + Sync {}

impl<T: HasDisplayHandle + HasWindowHandle + Send + Sync> Window for T {}

/// A window for a [`Player`], which may be on another thread.
pub struct Pane {
    pub(crate) display: RawDisplayHandle,
    pub(crate) window: RawWindowHandle,
    /// Keeps both of them valid.
    _window: Arc<dyn Window>,
}

// SAFETY: the handles are only given to Vulkan. That takes windows of Windows and Wayland
// on any thread, and the client opens no others. `_window` may go to other threads itself.
unsafe impl Send for Pane {}

impl Pane {
    /// Has to be called on the thread that made the window: Windows tells no other one.
    pub fn new(window: Arc<dyn Window>) -> Result<Self, Error> {
        let missing = |_| Error::Missing("the window is gone");
        Ok(Self {
            display: window.display_handle().map_err(missing)?.as_raw(),
            window: window.window_handle().map_err(missing)?.as_raw(),
            _window: window,
        })
    }
}

/// How early a picture has to be handed over to be seen at the next refresh of the screen.
#[derive(Clone, Copy, Debug)]
pub struct Lead {
    /// At least this long before.
    pub least: Duration,
    /// What the driver and Windows need after the drawing.
    pub spare: Duration,
    /// Every picture is seen, one per refresh, so more of them would queue up. Otherwise,
    /// the first one since the last refresh is seen, and the others are not.
    pub queues: bool,
}

/// Decodes and draws, all on the thread that made it.
pub struct Player {
    decoder: Decoder,
    screen: Screen,
}

impl Player {
    /// Without a `method`, takes the one that suits the graphics chip. The window is
    /// black until the first picture.
    pub fn new(pane: Pane, size: (u32, u32), method: Option<Method>) -> Result<Self, Error> {
        let vulkan = Vulkan::new(&pane, method)?;
        let mut screen = Screen::new(&vulkan, pane, size)?;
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

    /// Nothing if pictures can be handed over at any time.
    pub fn lead(&self) -> Result<Option<Lead>, Error> {
        self.screen.lead()
    }

    /// The handle of the window, if it is one of Windows.
    pub fn window(&self) -> Option<isize> {
        self.screen.window()
    }

    /// Takes one whole frame. Frames have to come in order, without gaps, and start
    /// with a keyframe.
    ///
    /// If the graphics chip cannot decode this video, the processor does it from then on,
    /// and `method` changes. That starts with this frame, so it should be a keyframe.
    pub fn decode(&mut self, frame: &[u8]) -> Result<Picture, Error> {
        let result = self.decoder.decode(frame);
        if result.is_ok() || !self.decoder.is_refused() {
            return result;
        }
        self.decoder = self.decoder.on_processor()?;
        self.decoder.decode(frame)
    }

    /// Something that decodes on another thread while this one draws, if this method can
    /// do that. All frames have to go there then, and what comes out of it to `finish`.
    pub fn feeder(&self) -> Result<Option<Feeder>, Error> {
        self.decoder.feeder()
    }

    /// Waits until a frame from the feeder is decoded.
    pub fn finish(&mut self, fed: Fed) -> Result<Picture, Error> {
        self.decoder.finish(fed)
    }

    /// Draws a picture into a window of this size and waits until the graphics chip is
    /// done. Returns false if the desktop did not take it, such as for a hidden window.
    pub fn show(&mut self, picture: &Picture, size: (u32, u32)) -> Result<bool, Error> {
        self.screen.show(Some(picture), size)
    }

    /// When the picture that was shown last was decoded, if that was only after `show`
    /// began: the graphics chip decodes and draws while we wait.
    pub fn decoded(&self) -> Option<Instant> {
        self.screen.decoded()
    }

    /// From now on, `watched` says how bright this point of the picture is, from 0 to 1 in
    /// both directions.
    pub fn watch(&mut self, point: (f32, f32)) {
        self.screen.watch(point);
    }

    /// How bright that point was in the window after the last drawing, from 0 to 255.
    /// Nothing if the desktop does not let us read our window.
    pub fn watched(&self) -> Option<u8> {
        self.screen.watched()
    }

    /// Makes a window of this size black, except for a notice.
    pub fn clear(&mut self, size: (u32, u32)) -> Result<bool, Error> {
        self.screen.show(None, size)
    }

    /// Changes what is on top of everything drawn from now on.
    pub fn lay_over(&mut self, scene: &Scene) -> Result<(), Error> {
        self.screen.lay_over(scene)
    }
}
