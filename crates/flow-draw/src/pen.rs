//! Draws the parts that windows have in common, in the units of their design.

use crate::{
    canvas::{Area, Canvas, Colour, Fonts, Letters, Stroke},
    theme::*,
};

fn corner(size: (u32, u32), room: (f32, f32), scale: f32) -> (f32, f32) {
    let free = |pixels: u32, needed: f32| ((pixels as f32 - needed * scale) / 2.0).max(0.0);
    (free(size.0, room.0).round(), free(size.1, room.1).round())
}

/// The place in the design under this pixel of the window.
pub fn under(mouse: (f64, f64), size: (u32, u32), room: (f32, f32), scale: f32) -> (f32, f32) {
    let (left, top) = corner(size, room, scale);
    (
        (mouse.0 as f32 - left) / scale,
        (mouse.1 as f32 - top) / scale,
    )
}

pub const CHECK: [Stroke; 2] = [
    Stroke::Line([4.0, 12.0, 9.0, 17.0]),
    Stroke::Line([9.0, 17.0, 20.0, 6.0]),
];
pub const CROSS: [Stroke; 2] = [
    Stroke::Line([6.0, 6.0, 18.0, 18.0]),
    Stroke::Line([18.0, 6.0, 6.0, 18.0]),
];

/// Back to where the user came from: `arrow-left` of Lucide.
pub const BACK: [Stroke; 3] = [
    Stroke::Line([19.0, 12.0, 5.0, 12.0]),
    Stroke::Line([5.0, 12.0, 12.0, 19.0]),
    Stroke::Line([5.0, 12.0, 12.0, 5.0]),
];

/// A wheel with six teeth, for settings.
pub const GEAR: [Stroke; 25] = [
    Stroke::Ring([12.0, 12.0, 3.0]),
    Stroke::Line([9.7, 5.4, 10.0, 2.2]),
    Stroke::Line([10.0, 2.2, 14.0, 2.2]),
    Stroke::Line([14.0, 2.2, 14.3, 5.4]),
    Stroke::Line([14.3, 5.4, 16.6, 6.7]),
    Stroke::Line([16.6, 6.7, 19.5, 5.4]),
    Stroke::Line([19.5, 5.4, 21.5, 8.8]),
    Stroke::Line([21.5, 8.8, 18.9, 10.7]),
    Stroke::Line([18.9, 10.7, 18.9, 13.3]),
    Stroke::Line([18.9, 13.3, 21.5, 15.2]),
    Stroke::Line([21.5, 15.2, 19.5, 18.6]),
    Stroke::Line([19.5, 18.6, 16.6, 17.3]),
    Stroke::Line([16.6, 17.3, 14.3, 18.6]),
    Stroke::Line([14.3, 18.6, 14.0, 21.8]),
    Stroke::Line([14.0, 21.8, 10.0, 21.8]),
    Stroke::Line([10.0, 21.8, 9.7, 18.6]),
    Stroke::Line([9.7, 18.6, 7.4, 17.3]),
    Stroke::Line([7.4, 17.3, 4.5, 18.6]),
    Stroke::Line([4.5, 18.6, 2.5, 15.2]),
    Stroke::Line([2.5, 15.2, 5.1, 13.3]),
    Stroke::Line([5.1, 13.3, 5.1, 10.7]),
    Stroke::Line([5.1, 10.7, 2.5, 8.8]),
    Stroke::Line([2.5, 8.8, 4.5, 5.4]),
    Stroke::Line([4.5, 5.4, 7.4, 6.7]),
    Stroke::Line([7.4, 6.7, 9.7, 5.4]),
];

/// Draws in units of the design.
pub struct Pen<'a> {
    pub canvas: Canvas,
    pub fonts: &'a Fonts,
    pub scale: f32,
    corner: (f32, f32),
}

impl<'a> Pen<'a> {
    /// Starts a picture of `size` pixels. The design has the size `room`, and stays in the
    /// middle if the desktop gives the window another size.
    pub fn new(fonts: &'a Fonts, size: (u32, u32), room: (f32, f32), scale: f32) -> Self {
        let (width, height) = (size.0 as f32, size.1 as f32);
        let mut canvas = Canvas::new(size.0 as usize, size.1 as usize);
        canvas.fill(Area::new(0.0, 0.0, width, height), 0.0, |_, _| {
            (theme().void, 1.0)
        });
        Self {
            canvas,
            fonts,
            scale,
            corner: corner(size, room, scale),
        }
    }

    /// The logo with a title beside it, at the top.
    pub fn header(&mut self, edge: f32, title: &str) {
        self.canvas
            .logo(self.place(Area::new(edge, 20.0, 32.0, 32.0)));
        let letters = self.fonts.titles(17.0 * self.scale);
        self.write(letters, title, (edge + 44.0, 20.0), 32.0, theme().text);
    }

    pub fn place(&self, area: Area) -> Area {
        let (x, y) = self.corner;
        Area {
            left: x + area.left * self.scale,
            top: y + area.top * self.scale,
            right: x + area.right * self.scale,
            bottom: y + area.bottom * self.scale,
        }
    }

    pub fn fill(&mut self, area: Area, radius: f32, colour: Colour) {
        let area = self.place(area);
        self.canvas
            .fill(area, radius * self.scale, |_, _| (colour, 1.0));
    }

    pub fn border(&mut self, area: Area, radius: f32, width: f32, colour: Colour) {
        let (area, scale) = (self.place(area), self.scale);
        self.canvas
            .border(area, radius * scale, width * scale, colour, 1.0);
    }

    pub fn write(
        &mut self,
        letters: Letters<'_>,
        text: &str,
        (x, y): (f32, f32),
        height: f32,
        colour: Colour,
    ) {
        let at = (
            self.corner.0 + x * self.scale,
            self.corner.1 + y * self.scale,
        );
        self.canvas
            .write(letters, text, at, height * self.scale, colour);
    }

    pub fn strokes(&mut self, strokes: &[Stroke], (x, y): (f32, f32), size: f32, colour: Colour) {
        let at = (
            self.corner.0 + x * self.scale,
            self.corner.1 + y * self.scale,
        );
        let strokes = strokes.iter().map(|stroke| (*stroke, 1.0));
        self.canvas
            .icon(at, size * self.scale, 2.5, colour, strokes);
    }

    pub fn tick(&mut self, area: Area, text: &str, on: bool, hot: bool) {
        if hot {
            self.fill(area, 6.0, theme().header);
        }
        let square = Area::new(area.left + 6.0, area.top + 5.0, 18.0, 18.0);
        self.fill(square, 4.0, if on { theme().amber } else { theme().panel });
        self.border(
            square,
            4.0,
            1.0,
            if on { theme().amber } else { theme().dim },
        );
        if on {
            self.strokes(&CHECK, (square.left + 2.0, square.top + 2.0), 14.0, INK);
        }
        let words = self.fonts.words(13.0 * self.scale);
        self.write(
            words,
            text,
            (area.left + 34.0, area.top),
            28.0,
            theme().text,
        );
    }

    /// One of several, of which only one can be on.
    pub fn radio(&mut self, area: Area, text: &str, on: bool, hot: bool) {
        if hot {
            self.fill(area, 6.0, theme().header);
        }
        let ring = Area::new(area.left + 6.0, area.top + 5.0, 18.0, 18.0);
        let (width, edge) = if on {
            (2.0, theme().amber)
        } else {
            (1.0, theme().dim)
        };
        self.fill(ring, 9.0, theme().panel);
        self.border(ring, 9.0, width, edge);
        if on {
            let dot = Area::new(ring.left + 5.0, ring.top + 5.0, 8.0, 8.0);
            self.fill(dot, 4.0, theme().amber);
        }
        let words = self.fonts.words(13.0 * self.scale);
        let place = (area.left + 34.0, area.top);
        self.write(words, text, place, 28.0, theme().text);
    }

    /// The same as a button.
    pub fn choice(&mut self, area: Area, text: &str, on: bool, hot: bool) {
        self.button(area, text, false, hot);
        if on {
            self.border(area, 6.0, 2.0, theme().amber);
        }
    }

    /// A button that does nothing at the moment.
    pub fn faded(&mut self, area: Area, text: &str) {
        self.border(area, 6.0, 1.0, theme().border);
        let letters = self.fonts.titles(13.0 * self.scale);
        let width = letters.width(text) / self.scale;
        let left = (area.left + area.right - width) / 2.0;
        let height = area.bottom - area.top;
        self.write(letters, text, (left, area.top), height, theme().dim);
    }

    pub fn button(&mut self, area: Area, text: &str, main: bool, hot: bool) {
        let (back, front) = match (main, hot) {
            (true, false) => (theme().amber, INK),
            (true, true) => (theme().bright, INK),
            (false, false) => (theme().panel, theme().text),
            (false, true) => (theme().active, theme().text),
        };
        self.fill(area, 6.0, back);
        if !main {
            self.border(area, 6.0, 1.0, theme().border);
        }
        let letters = self.fonts.titles(13.0 * self.scale);
        let width = letters.width(text) / self.scale;
        let left = (area.left + area.right - width) / 2.0;
        self.write(
            letters,
            text,
            (left, area.top),
            area.bottom - area.top,
            front,
        );
    }

    /// A button with an icon.
    pub fn pick(&mut self, area: Area, icon: &[Stroke], on: bool, hot: bool) {
        let theme = theme();
        self.fill(area, 6.0, if hot { theme.active } else { theme.panel });
        let (width, edge) = if on {
            (2.0, theme.amber)
        } else {
            (1.0, theme.border)
        };
        self.border(area, 6.0, width, edge);
        let place = (
            (area.left + area.right) / 2.0 - 9.0,
            (area.top + area.bottom) / 2.0 - 9.0,
        );
        let colour = if on { theme.amber } else { theme.muted };
        self.strokes(icon, place, 18.0, colour);
    }

    /// A page in a list of pages, as in the settings of Remote.
    pub fn entry(&mut self, area: Area, icon: &[Stroke], text: &str, on: bool, hot: bool) {
        let theme = theme();
        let mut colour = if hot { theme.text } else { theme.muted };
        if on {
            colour = theme.amber;
            let place = self.place(area);
            let glow = |_: f32, _: f32| (theme.amber, 0.18);
            self.canvas.fill(place, 6.0 * self.scale, glow);
            self.border(area, 6.0, 1.0, theme.amber);
        } else if hot {
            self.fill(area, 6.0, theme.active);
        }
        self.strokes(icon, (area.left + 9.0, area.top + 8.0), 16.0, colour);
        let letters = self.fonts.titles(12.0 * self.scale);
        let room = (area.right - area.left - 42.0) * self.scale;
        let text = shortened(letters, text, room);
        let height = area.bottom - area.top;
        self.write(letters, &text, (area.left + 34.0, area.top), height, colour);
    }

    /// Writes over several lines, and returns where the next text begins.
    pub fn paragraph(
        &mut self,
        text: &str,
        (left, mut top): (f32, f32),
        width: f32,
        colour: Colour,
    ) -> f32 {
        const LINE: f32 = 20.0;
        let words = self.fonts.words(13.0 * self.scale);
        for line in words.wrap(text, width * self.scale, 8) {
            self.write(words, &line, (left, top), LINE, colour);
            top += LINE;
        }
        top + 12.0
    }

    /// Which part of something long this is: the first one shown, how many are shown, and all.
    pub fn mark(
        &mut self,
        left: f32,
        (top, height): (f32, f32),
        (first, shown, all): (usize, usize, usize),
    ) {
        if all > shown {
            let part = |count: usize| height * count as f32 / all as f32;
            // One that is too short cannot be seen.
            let long = part(shown).max(12.0);
            let top = top + (height - long) * first as f32 / (all - shown) as f32;
            self.fill(Area::new(left, top, 3.0, long), 1.5, theme().border);
        }
    }

    /// Three dots above each other, for more about something.
    pub fn dots(&mut self, area: Area, hot: bool) {
        if hot {
            self.fill(area, 8.0, theme().active);
        }
        let (x, y) = (
            (area.left + area.right) / 2.0,
            (area.top + area.bottom) / 2.0,
        );
        for dot in [-7.0, 0.0, 7.0] {
            let dot = Area::new(x - 2.0, y + dot - 2.0, 4.0, 4.0);
            self.fill(dot, 2.0, if hot { theme().text } else { theme().muted });
        }
    }

    /// Where people type.
    pub fn field(&mut self, area: Area, letters: Letters<'_>, text: &str, focus: bool) {
        self.fill(area, 6.0, theme().panel);
        self.border(area, 6.0, 1.0, theme().border);
        let (left, room) = (area.left + 12.0, area.right - area.left - 28.0);
        // The end of a long text is where the user types.
        let mut shown = text;
        while letters.width(shown) / self.scale > room {
            let mut rest = shown.chars();
            rest.next();
            shown = rest.as_str();
        }
        let height = area.bottom - area.top;
        self.write(letters, shown, (left, area.top), height, theme().text);
        if focus {
            let at = left + letters.width(shown) / self.scale + 2.0;
            let mark = Area::new(at, area.top + height / 4.0, 1.5, height / 2.0);
            self.fill(mark, 0.0, theme().amber);
        }
    }

    /// Shows what the keyboard reaches.
    pub fn focus(&mut self, area: Area) {
        let area = Area {
            left: area.left - 2.0,
            top: area.top - 2.0,
            right: area.right + 2.0,
            bottom: area.bottom + 2.0,
        };
        self.border(area, 8.0, 1.5, theme().amber);
    }
}

/// Cuts a text that is too long for its place.
pub fn shortened(letters: Letters<'_>, text: &str, room: f32) -> String {
    if letters.width(text) <= room {
        return text.to_owned();
    }
    let mut short = text.to_owned();
    while short.pop().is_some() {
        let cut = format!("{}...", short.trim_end());
        if letters.width(&cut) <= room {
            return cut;
        }
    }
    short
}
