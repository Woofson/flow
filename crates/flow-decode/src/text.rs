//! Turning text into a grey picture, to say in the window what is going on.

use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster, get_raster_width};

const WEIGHT: FontWeight = FontWeight::Regular;
/// Dark, but not black, so that the box can be seen on a black window.
const BACKGROUND: u8 = 40;
/// Longer text is cut off. Some of it comes from the host.
const MAX_LINES: usize = 12;
const MAX_COLUMNS: usize = 80;

/// One byte for each pixel, from black to white.
#[derive(Debug)]
pub struct Grey {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Draws white text on a dark box that fits into a window of this size, if the window is
/// not tiny.
pub fn draw(text: &str, window: (u32, u32)) -> Grey {
    let font = if window.1 >= 1200 {
        RasterHeight::Size32
    } else {
        RasterHeight::Size24
    };
    let (advance, line) = (get_raster_width(WEIGHT, font), font.val() * 5 / 4);
    let edge = font.val();
    let room = (window.0 as usize).saturating_sub(2 * edge) / advance;
    let lines = wrap(text, room.clamp(8, MAX_COLUMNS));
    let columns = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let (width, height) = (columns * advance + 2 * edge, lines.len() * line + 2 * edge);
    let mut pixels = vec![BACKGROUND; width * height];
    for (row, text) in lines.iter().enumerate() {
        for (column, letter) in text.chars().enumerate() {
            let known = get_raster(letter, WEIGHT, font);
            let Some(shape) = known.or_else(|| get_raster('?', WEIGHT, font)) else {
                continue;
            };
            let (left, top) = (edge + column * advance, edge + row * line);
            for (y, shades) in shape.rows().enumerate() {
                for (x, shade) in shades.iter().enumerate() {
                    let light = u32::from(255 - BACKGROUND) * u32::from(*shade) / 255;
                    pixels[(top + y) * width + left + x] = BACKGROUND + light as u8;
                }
            }
        }
    }
    Grey {
        width: width as u32,
        height: height as u32,
        pixels,
    }
}

/// Breaks text between words, and inside words that are longer than a line.
fn wrap(text: &str, columns: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        let mut used = 0;
        for word in paragraph.split_whitespace() {
            let letters: Vec<char> = word.chars().collect();
            if used > 0 && used + 1 + letters.len() > columns {
                lines.push(std::mem::take(&mut line));
                used = 0;
            }
            if used > 0 {
                line.push(' ');
                used += 1;
            }
            for letter in letters {
                if used == columns {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                line.push(letter);
                used += 1;
            }
            if lines.len() >= MAX_LINES {
                break;
            }
        }
        lines.push(line);
    }
    lines.truncate(MAX_LINES);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_broken_between_words() {
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("a\n\nb", 7), ["a", "", "b"]);
        assert_eq!(wrap("abcdefghij kl", 4), ["abcd", "efgh", "ij", "kl"]);
        assert_eq!(wrap(&"word ".repeat(1000), 9).len(), MAX_LINES);
        assert_eq!(wrap(&"x".repeat(100_000), 9).len(), MAX_LINES);
    }

    #[test]
    fn a_box_has_light_letters_and_fits_the_window() {
        let long = "Connecting to 192.168.1.10:47600 and waiting for an answer. ".repeat(3);
        for window in [(1920, 1080), (5120, 1440), (640, 480)] {
            let grey = draw(&long, window);
            assert_eq!(grey.pixels.len(), (grey.width * grey.height) as usize);
            assert!(grey.width <= window.0, "{grey:?}");
            assert_eq!(grey.pixels[0], BACKGROUND);
            assert!(grey.pixels.iter().any(|p| *p > 200));
        }
    }

    #[test]
    fn strange_text_does_no_harm() {
        for text in ["", "\u{1F600}\u{7}\t\u{202E}æøå", "\n\n\n"] {
            for window in [(0, 0), (1, 1), (1920, 1080)] {
                let grey = draw(text, window);
                assert!(grey.width > 0 && grey.height > 0);
            }
        }
    }
}
