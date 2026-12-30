//! Drawing shapes and letters into normal memory, for what lies on top of the video.

use ab_glyph::{Font, FontRef, Glyph, PxScale, ScaleFont, point};

/// Red, green and blue, from 0 to 1, as they are on the screen.
pub type Colour = [f32; 3];

/// The first and the last corner.
#[derive(Clone, Copy)]
pub struct Area {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Area {
    pub fn new(left: f32, top: f32, width: f32, height: f32) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// How far a point is outside of this area with round corners. Negative inside.
    fn distance(&self, radius: f32, x: f32, y: f32) -> f32 {
        let from = |at: f32, low: f32, high: f32| {
            (at - (low + high) / 2.0).abs() - (high - low) / 2.0 + radius
        };
        let (x, y) = (
            from(x, self.left, self.right),
            from(y, self.top, self.bottom),
        );
        x.max(0.0).hypot(y.max(0.0)) + x.max(y).min(0.0) - radius
    }
}

/// How much of a pixel is covered, if its middle is this far outside of a shape.
fn covered(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Lines with round ends, and circles, on a grid of 24 by 24, like the icons of Lucide.
#[derive(Clone, Copy)]
pub enum Stroke {
    /// From x and y to x and y.
    Line([f32; 4]),
    /// The middle, and the radius.
    Ring([f32; 3]),
}

impl Stroke {
    /// How far a point is from the middle of the line.
    fn distance(self, x: f32, y: f32) -> f32 {
        match self {
            Self::Line([x1, y1, x2, y2]) => {
                let (along, down) = (x2 - x1, y2 - y1);
                let square = (along * along + down * down).max(f32::MIN_POSITIVE);
                let part = ((x - x1) * along + (y - y1) * down) / square;
                let part = part.clamp(0.0, 1.0);
                (x - x1 - part * along).hypot(y - y1 - part * down)
            }
            Self::Ring([middle_x, middle_y, radius]) => {
                ((x - middle_x).hypot(y - middle_y) - radius).abs()
            }
        }
    }
}

/// A font in one size, given like in CSS.
#[derive(Clone, Copy)]
pub struct Letters<'a> {
    font: &'a FontRef<'static>,
    size: f32,
}

impl Letters<'_> {
    fn scale(self) -> PxScale {
        let units = self.font.units_per_em().unwrap_or(1000.0);
        PxScale::from(self.size * self.font.height_unscaled() / units)
    }

    /// The letters with their places, and where the next one would be.
    fn arrange(self, text: &str, left: f32, base: f32) -> (Vec<Glyph>, f32) {
        let font = self.font.as_scaled(self.scale());
        let mut x = left;
        let mut before = None;
        let mut letters = Vec::new();
        for letter in text.chars() {
            let mut id = font.glyph_id(letter);
            if id.0 == 0 {
                id = font.glyph_id('?');
            }
            if let Some(before) = before.replace(id) {
                x += font.kern(before, id);
            }
            letters.push(id.with_scale_and_position(self.scale(), point(x, base)));
            x += font.h_advance(id);
        }
        (letters, x)
    }

    pub fn width(self, text: &str) -> f32 {
        self.arrange(text, 0.0, 0.0).1
    }

    /// Where letters stand in a line of this height.
    fn base(self, height: f32) -> f32 {
        let font = self.font.as_scaled(self.scale());
        (height - font.height()) / 2.0 + font.ascent()
    }

    /// Breaks text between words, and inside words that are longer than a line.
    pub fn wrap(self, text: &str, width: f32, most: usize) -> Vec<String> {
        // Some text comes from the host.
        const LONGEST: usize = 2000;
        let text: String = text.chars().take(LONGEST).collect();
        let mut lines = Vec::new();
        for paragraph in text.lines() {
            let mut line = String::new();
            for word in paragraph.split_whitespace() {
                let longer = if line.is_empty() {
                    word.to_owned()
                } else {
                    format!("{line} {word}")
                };
                if self.width(&longer) <= width {
                    line = longer;
                    continue;
                }
                if !line.is_empty() {
                    lines.push(std::mem::take(&mut line));
                }
                for letter in word.chars() {
                    line.push(letter);
                    if line.chars().count() > 1 && self.width(&line) > width {
                        line.pop();
                        lines.push(std::mem::replace(&mut line, letter.into()));
                    }
                }
                if lines.len() >= most {
                    break;
                }
            }
            lines.push(line);
            if lines.len() >= most {
                break;
            }
        }
        lines.truncate(most);
        lines
    }
}

/// The fonts, which are part of the program.
pub struct Fonts {
    words: FontRef<'static>,
    titles: FontRef<'static>,
    numbers: FontRef<'static>,
}

impl Default for Fonts {
    fn default() -> Self {
        Self::new()
    }
}

impl Fonts {
    pub fn new() -> Self {
        // They do not change after the program is built, and the tests read them too.
        let read = |bytes| FontRef::try_from_slice(bytes).expect("the fonts are whole");
        Self {
            words: read(include_bytes!("../fonts/Inter-Medium.ttf")),
            titles: read(include_bytes!("../fonts/Inter-SemiBold.ttf")),
            numbers: read(include_bytes!("../fonts/JetBrainsMono-Regular.ttf")),
        }
    }

    pub fn words(&self, size: f32) -> Letters<'_> {
        let font = &self.words;
        Letters { font, size }
    }

    pub fn titles(&self, size: f32) -> Letters<'_> {
        let font = &self.titles;
        Letters { font, size }
    }

    pub fn numbers(&self, size: f32) -> Letters<'_> {
        let font = &self.numbers;
        Letters { font, size }
    }
}

/// A picture that can be seen through.
pub struct Canvas {
    width: usize,
    height: usize,
    /// Colours are multiplied with how solid the pixel is, which is the last number.
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![[0.0; 4]; width * height],
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width as u32, self.height as u32)
    }

    /// One byte for each of red, green, blue and how solid it is.
    pub fn bytes(&self) -> Vec<u8> {
        let numbers = self.pixels.iter().flatten();
        numbers
            .map(|n| (n.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect()
    }

    fn put(&mut self, x: usize, y: usize, colour: Colour, solid: f32) {
        if x >= self.width || y >= self.height || solid <= 0.0 {
            return;
        }
        let pixel = &mut self.pixels[y * self.width + x];
        let [red, green, blue] = colour;
        for (below, above) in pixel.iter_mut().zip([red, green, blue, 1.0]) {
            *below = above * solid + *below * (1.0 - solid);
        }
    }

    /// Asks for the colour of every pixel, and how solid it is. The middle of the first
    /// one is at 0.5.
    fn each(&mut self, area: Area, look: impl Fn(f32, f32) -> (Colour, f32)) {
        let limit = |at: f32, most: usize| (at.max(0.0) as usize).min(most);
        let (left, right) = (area.left.floor(), area.right.ceil());
        let (top, bottom) = (area.top.floor(), area.bottom.ceil());
        for y in limit(top, self.height)..limit(bottom, self.height) {
            for x in limit(left, self.width)..limit(right, self.width) {
                let (colour, solid) = look(x as f32 + 0.5, y as f32 + 0.5);
                self.put(x, y, colour, solid);
            }
        }
    }

    /// Fills an area with round corners. `look` says how each place of it looks.
    pub fn fill(&mut self, area: Area, radius: f32, look: impl Fn(f32, f32) -> (Colour, f32)) {
        self.each(area, |x, y| {
            let (colour, solid) = look(x, y);
            (colour, solid * covered(area.distance(radius, x, y)))
        });
    }

    /// A line along the inside of an area with round corners.
    pub fn border(&mut self, area: Area, radius: f32, width: f32, colour: Colour, solid: f32) {
        self.each(area, |x, y| {
            let distance = area.distance(radius, x, y);
            let part = covered(distance) - covered(distance + width);
            (colour, solid * part)
        });
    }

    /// What `box-shadow` does in CSS: a soft copy, `down` below the area and only outside
    /// of it.
    pub fn shadow(
        &mut self,
        area: Area,
        radius: f32,
        (down, blur): (f32, f32),
        colour: Colour,
        solid: f32,
    ) {
        // How much of a blurred stripe is left at each place. Close to the integral of the
        // normal distribution, with half of `blur` as its standard deviation.
        let soft = |count: usize, low: f32, high: f32| -> Vec<f32> {
            let step = |distance: f32| (1.7 * distance / blur.max(0.1)).tanh();
            let places = (0..count).map(|at| at as f32 + 0.5);
            places
                .map(|at| (step(at - low) - step(at - high)) / 2.0)
                .collect()
        };
        let across = soft(self.width, area.left, area.right);
        let along = soft(self.height, area.top + down, area.bottom + down);
        for (y, row) in along.iter().enumerate() {
            for (x, column) in across.iter().enumerate() {
                let shade = solid * row * column;
                // Less than this cannot be seen.
                if shade > 0.001 {
                    let distance = area.distance(radius, x as f32 + 0.5, y as f32 + 0.5);
                    self.put(x, y, colour, shade * (1.0 - covered(distance)));
                }
            }
        }
    }

    /// Draws strokes in a square with this corner and size. Each says how solid it is.
    pub fn icon(
        &mut self,
        (left, top): (f32, f32),
        size: f32,
        width: f32,
        colour: Colour,
        strokes: impl IntoIterator<Item = (Stroke, f32)>,
    ) {
        let unit = size / 24.0;
        for (stroke, solid) in strokes {
            self.each(Area::new(left, top, size, size), |x, y| {
                let distance = stroke.distance((x - left) / unit, (y - top) / unit);
                (colour, solid * covered((distance - width / 2.0) * unit))
            });
        }
    }

    /// Draws the logo as large as this area.
    pub fn logo(&mut self, area: Area) {
        if let Some(logo) = flow_core::logo::logo((area.right - area.left) as usize) {
            self.picture(area, &logo.bytes, logo.size);
        }
    }

    /// Draws a square picture into an area. `bytes` has red, green, blue and how solid it
    /// is, for each of `count` times `count` pixels. It should not be smaller than the area.
    fn picture(&mut self, area: Area, bytes: &[u8], count: usize) {
        let step = count as f32 / (area.right - area.left).max(1.0);
        let (pixels, _) = bytes.as_chunks::<4>();
        self.each(area, |x, y| {
            // The average of everything that this pixel covers.
            let range = |at: f32| {
                let first = ((at - 0.5) * step).max(0.0) as usize;
                let last = ((at + 0.5) * step).max(0.0).ceil() as usize;
                first..last.min(count)
            };
            let (across, along) = (range(x - area.left), range(y - area.top));
            let mut sum = [0.0; 4];
            let mut number = 0.0_f32;
            for row in along {
                for pixel in pixels
                    .iter()
                    .skip(row * count)
                    .take(count)
                    .skip(across.start)
                    .take(across.len())
                {
                    let [red, green, blue, solid] = pixel.map(|n| f32::from(n) / 255.0);
                    for (sum, n) in sum.iter_mut().zip([red, green, blue, 1.0]) {
                        *sum += n * solid;
                    }
                    number += 1.0;
                }
            }
            let [red, green, blue, solid] = sum;
            let colour = [red, green, blue].map(|n| n / solid.max(0.001));
            (colour, solid / number.max(1.0))
        });
    }

    /// Writes one line of text into a line of this height.
    pub fn write(
        &mut self,
        letters: Letters<'_>,
        text: &str,
        (left, top): (f32, f32),
        height: f32,
        colour: Colour,
    ) {
        // Letters are sharper if they stand on whole pixels.
        let base = (top + letters.base(height)).round();
        for glyph in letters.arrange(text, left, base).0 {
            let Some(outline) = letters.font.outline_glyph(glyph) else {
                continue;
            };
            let corner = outline.px_bounds().min;
            outline.draw(|x, y, part| {
                let (x, y) = (corner.x + x as f32, corner.y + y as f32);
                if x >= 0.0 && y >= 0.0 {
                    self.put(x as usize, y as usize, colour, part.min(1.0));
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_broken_between_words() {
        let fonts = Fonts::new();
        let mono = fonts.numbers(10.0);
        let room = |letters: usize| mono.width(&"x".repeat(letters)) + 0.1;
        assert_eq!(mono.wrap("one two three", room(7), 9), ["one two", "three"]);
        assert_eq!(mono.wrap("a\n\nb", room(7), 9), ["a", "", "b"]);
        assert_eq!(
            mono.wrap("abcdefghij kl", room(4), 9),
            ["abcd", "efgh", "ij", "kl"]
        );
        assert_eq!(mono.wrap(&"word ".repeat(1000), room(9), 9).len(), 9);
        assert_eq!(mono.wrap(&"x".repeat(100_000), room(9), 9).len(), 9);
        // Not even one letter fits, but it ends.
        assert_eq!(mono.wrap("abc", 0.0, 9), ["a", "b", "c"]);
    }

    #[test]
    fn letters_have_the_size_that_css_gives_them() {
        // Every letter of this font is 0.6 em wide.
        let width = Fonts::new().numbers(20.0).width("abc");
        assert!((width - 36.0).abs() < 0.1, "{width}");
    }

    #[test]
    fn round_corners_and_lines_are_where_they_belong() {
        let area = Area::new(10.0, 10.0, 40.0, 20.0);
        let mut canvas = Canvas::new(60, 40);
        canvas.fill(area, 8.0, |_, _| ([1.0, 0.5, 0.0], 1.0));
        let at = |canvas: &Canvas, x: usize, y: usize| canvas.pixels[y * 60 + x];
        assert_eq!(at(&canvas, 30, 20), [1.0, 0.5, 0.0, 1.0]);
        assert_eq!(at(&canvas, 10, 10)[3], 0.0);
        assert_eq!(at(&canvas, 18, 10)[3], 1.0);
        assert_eq!(at(&canvas, 9, 20)[3], 0.0);

        let mut canvas = Canvas::new(60, 40);
        canvas.border(area, 0.0, 1.0, [1.0; 3], 1.0);
        assert_eq!(at(&canvas, 10, 20)[3], 1.0);
        assert_eq!(at(&canvas, 11, 20)[3], 0.0);

        // The shadow gets weaker with the distance, and is not under the area.
        let mut canvas = Canvas::new(60, 40);
        canvas.shadow(area, 0.0, (0.0, 10.0), [0.0; 3], 1.0);
        assert_eq!(at(&canvas, 30, 20)[3], 0.0);
        assert!(at(&canvas, 30, 31)[3] > at(&canvas, 30, 36)[3]);
    }
}
