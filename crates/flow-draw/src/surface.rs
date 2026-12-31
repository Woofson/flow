//! Brings a picture from normal memory to a window. For windows without video.

use std::{error::Error, num::NonZeroU32, rc::Rc};

use softbuffer::{Context, Surface};
use winit::{
    event_loop::{ActiveEventLoop, OwnedDisplayHandle},
    window::Window,
};

use crate::{
    canvas::{Area, Canvas, Fonts},
    pen::{CROSS, Pen},
    theme::theme,
};

/// The height of our own title bar, in units of the design.
pub const BAR: f32 = 32.0;

/// A title bar for desktops that have none.
struct Bar {
    title: String,
    fonts: Fonts,
    /// Where the mouse is, in pixels of the window.
    mouse: (f64, f64),
}

/// What a click on our own title bar did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    Close,
    /// The user moves the window.
    Moves,
}

/// The button that closes the window, in a bar of this width.
fn close_button(width: f32) -> Area {
    Area::new(width - BAR, 2.0, 28.0, 28.0)
}

impl Bar {
    fn is_on_close(&self, width: u32, scale: f32) -> bool {
        let (x, y) = (self.mouse.0 as f32 / scale, self.mouse.1 as f32 / scale);
        let button = close_button(width as f32 / scale);
        (button.left..button.right).contains(&x) && (button.top..button.bottom).contains(&y)
    }

    fn draw(&self, (width, height): (u32, u32), scale: f32) -> Canvas {
        let room = (width as f32 / scale, height as f32 / scale);
        let mut pen = Pen::new(&self.fonts, (width, height), room, scale);
        pen.fill(Area::new(0.0, 0.0, room.0, BAR), 0.0, theme().header);
        let line = Area::new(0.0, BAR - 1.0, room.0, 1.0);
        pen.fill(line, 0.0, theme().border);
        let titles = self.fonts.titles(12.0 * scale);
        pen.write(titles, &self.title, (14.0, 0.0), BAR, theme().muted);
        let (button, hot) = (close_button(room.0), self.is_on_close(width, scale));
        if hot {
            pen.fill(button, 6.0, theme().active);
        }
        let colour = if hot { theme().red } else { theme().muted };
        pen.strokes(&CROSS, (button.left + 6.0, button.top + 6.0), 16.0, colour);
        pen.canvas
    }
}

pub struct Face {
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    pub window: Rc<Window>,
    bar: Option<Bar>,
}

impl Face {
    pub fn new(events: &ActiveEventLoop, window: Window) -> Result<Self, Box<dyn Error>> {
        let window = Rc::new(window);
        let context = Context::new(events.owned_display_handle())?;
        let surface = Surface::new(&context, window.clone())?;
        Ok(Self {
            surface,
            window,
            bar: None,
        })
    }

    /// Draws a title bar in the window, which needs the height [`BAR`] for it.
    pub fn with_bar(mut self, title: &str) -> Self {
        self.bar = Some(Bar {
            title: title.into(),
            fonts: Fonts::new(),
            mouse: (-1.0, -1.0),
        });
        self
    }

    /// Without our own title bar.
    pub fn size(&self) -> (u32, u32) {
        let (width, height) = self.window.inner_size().into();
        (width, height.saturating_sub(self.bar_height()))
    }

    /// In pixels.
    fn bar_height(&self) -> u32 {
        let height = (BAR * self.scale()).round() as u32;
        self.bar.as_ref().map_or(0, |_| height)
    }

    /// The mouse is here in the window. Returns the place below our own title bar.
    pub fn point(&mut self, mouse: (f64, f64)) -> (f64, f64) {
        let (width, scale) = (self.window.inner_size().width, self.scale());
        let below = mouse.1 - f64::from(self.bar_height());
        if let Some(bar) = &mut self.bar {
            let before = bar.is_on_close(width, scale);
            bar.mouse = mouse;
            if bar.is_on_close(width, scale) != before {
                self.window.request_redraw();
            }
        }
        (mouse.0, below)
    }

    /// The user has pressed the left button. Nothing, if that was not on our title bar.
    pub fn press(&self) -> Option<Pressed> {
        let bar = self.bar.as_ref()?;
        if !(0.0..f64::from(self.bar_height())).contains(&bar.mouse.1) {
            return None;
        }
        if bar.is_on_close(self.window.inner_size().width, self.scale()) {
            return Some(Pressed::Close);
        }
        // Not every desktop lets windows move.
        let _ = self.window.drag_window();
        Some(Pressed::Moves)
    }

    pub fn scale(&self) -> f32 {
        self.window.scale_factor() as f32
    }

    /// Shows what `draw` makes for this size and scale.
    pub fn show(
        &mut self,
        draw: impl FnOnce((u32, u32), f32) -> Canvas,
    ) -> Result<(), Box<dyn Error>> {
        let size = self.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            // It is minimized.
            return Ok(());
        };
        let scale = self.scale();
        let bar = (size.width, self.bar_height());
        let bar = self.bar.as_ref().map(|b| b.draw(bar, scale).bytes());
        let below = (size.width, self.size().1.max(1));
        let bytes = [bar.unwrap_or_default(), draw(below, scale).bytes()].concat();
        self.surface.resize(width, height)?;
        let mut buffer = self.surface.buffer_mut()?;
        for (to, [red, green, blue, _]) in buffer.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *to = u32::from_be_bytes([0, *red, *green, *blue]);
        }
        self.window.pre_present_notify();
        buffer.present()?;
        Ok(())
    }
}
