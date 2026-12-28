//! The logo of Remote Flow, which is part of the program.

use std::{io::Cursor, sync::OnceLock};

use image_webp::{DecodingError, WebPDecoder};

use crate::canvas::{Area, Canvas};

const FILE: &[u8] = include_bytes!("../../../assets/flow.webp");

/// A square picture.
struct Logo {
    /// Red, green, blue and how solid it is, for each pixel.
    bytes: Vec<u8>,
    size: usize,
}

/// Draws the logo as large as this area. Reads the file the first time.
pub fn draw_logo(canvas: &mut Canvas, area: Area) {
    static LOGO: OnceLock<Option<Logo>> = OnceLock::new();
    if let Some(logo) = LOGO.get_or_init(|| read().ok().flatten()) {
        canvas.picture(area, &logo.bytes, logo.size);
    }
}

/// `None` if there is nothing in the picture.
fn read() -> Result<Option<Logo>, DecodingError> {
    let mut file = WebPDecoder::new(Cursor::new(FILE))?;
    let (width, height) = file.dimensions();
    let (width, height) = (width as usize, height as usize);
    let mut bytes = vec![0; file.output_buffer_size().unwrap_or_default()];
    file.read_image(&mut bytes)?;
    if !file.has_alpha() {
        return Ok(None);
    }
    let (pixels, _) = bytes.as_chunks::<4>();

    // Without the empty edges, so that it is as large as it should be.
    let seen = pixels.iter().enumerate().filter(|(_, pixel)| pixel[3] > 8);
    let places = seen.map(|(i, _)| (i % width, i / width));
    let edges = places.fold(None, |edges, (x, y)| {
        let (left, top, right, bottom) = edges.unwrap_or((x, y, x, y));
        Some((left.min(x), top.min(y), right.max(x), bottom.max(y)))
    });
    let Some((left, top, right, bottom)) = edges else {
        return Ok(None);
    };
    let (across, along) = (right - left + 1, bottom - top + 1);
    let size = across.max(along);
    let (before, above) = ((size - across) / 2, (size - along) / 2);
    let mut square = vec![0; size * size * 4];
    for y in 0..along.min(height) {
        let from = ((top + y) * width + left) * 4;
        let to = ((above + y) * size + before) * 4;
        square[to..to + across * 4].copy_from_slice(&bytes[from..from + across * 4]);
    }
    Ok(Some(Logo {
        bytes: square,
        size,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_is_there_and_has_no_empty_edges() {
        let logo = read().unwrap().unwrap();
        assert!((300..2000).contains(&logo.size), "{}", logo.size);
        let (pixels, _) = logo.bytes.as_chunks::<4>();
        assert_eq!(pixels.len(), logo.size * logo.size);
        let column = |x: usize| pixels.iter().skip(x).step_by(logo.size).any(|p| p[3] > 8);
        assert!(column(0) && column(logo.size - 1));
    }
}
