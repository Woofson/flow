//! Brings a picture from normal memory to a window. For windows without video.

use std::{error::Error, num::NonZeroU32, rc::Rc};

use softbuffer::{Context, Surface};
use winit::{
    event_loop::{ActiveEventLoop, OwnedDisplayHandle},
    window::Window,
};

use crate::canvas::Canvas;

pub struct Face {
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    pub window: Rc<Window>,
}

impl Face {
    pub fn new(events: &ActiveEventLoop, window: Window) -> Result<Self, Box<dyn Error>> {
        let window = Rc::new(window);
        let context = Context::new(events.owned_display_handle())?;
        let surface = Surface::new(&context, window.clone())?;
        Ok(Self { surface, window })
    }

    pub fn size(&self) -> (u32, u32) {
        self.window.inner_size().into()
    }

    pub fn scale(&self) -> f32 {
        self.window.scale_factor() as f32
    }

    /// Shows what `draw` makes for this size and scale.
    pub fn show(
        &mut self,
        draw: impl FnOnce((u32, u32), f32) -> Canvas,
    ) -> Result<(), Box<dyn Error>> {
        let size = self.size();
        let (Some(width), Some(height)) = (NonZeroU32::new(size.0), NonZeroU32::new(size.1)) else {
            // It is minimized.
            return Ok(());
        };
        let picture = draw(size, self.scale());
        self.surface.resize(width, height)?;
        let mut buffer = self.surface.buffer_mut()?;
        let bytes = picture.bytes();
        for (to, [red, green, blue, _]) in buffer.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *to = u32::from_be_bytes([0, *red, *green, *blue]);
        }
        self.window.pre_present_notify();
        buffer.present()?;
        Ok(())
    }
}
