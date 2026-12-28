//! The logo of Remote, which is part of the program. One has a trail of small squares, which
//! need room. The other one is for icons.

use std::{io::Cursor, sync::OnceLock};

use image_webp::{DecodingError, WebPDecoder};

const LARGE: &[u8] = include_bytes!("../../../assets/RemoteNew.webp");
const SMALL: &[u8] = include_bytes!("../../../assets/RemoteIcon.webp");
/// From this size on, the small squares can be seen.
const ROOM: usize = 128;

/// A square picture.
pub struct Logo {
    /// Red, green, blue and how solid it is, for each pixel.
    pub bytes: Vec<u8>,
    pub size: usize,
}

/// The one that looks best with this many pixels. Reads its file the first time.
pub fn logo(size: usize) -> Option<&'static Logo> {
    static LOGOS: [OnceLock<Option<Logo>>; 2] = [const { OnceLock::new() }; 2];
    let [large, small] = &LOGOS;
    let (logo, file) = if size < ROOM {
        (small, SMALL)
    } else {
        (large, LARGE)
    };
    logo.get_or_init(|| read(file).ok().flatten()).as_ref()
}

/// The green of Remote and Brum, for things that go well.
const GREEN: [f32; 3] = [16.0, 185.0, 129.0];

/// The logo as an icon with `size` times `size` pixels, in the order of `Logo::bytes`. With
/// a green light in the corner if `lit`.
pub fn icon(size: usize, lit: bool) -> Vec<u8> {
    let logo = logo(size);
    let mut bytes = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let [mut red, mut green, mut blue, mut solid] = logo
                .map(|logo| logo.average(x, y, size))
                .unwrap_or_default();
            if lit {
                // The middle and the radius of the light, and how far this pixel is out.
                let (middle, radius) = (size as f32 * 0.77, size as f32 * 0.23);
                let away = |at: usize| at as f32 + 0.5 - middle;
                let out = away(x).hypot(away(y)) - radius;
                let part = |out: f32| (0.5 - out).clamp(0.0, 1.0);
                // Nothing right around it, so that it can be seen on the logo.
                solid *= 1.0 - part(out - size as f32 * 0.07);
                let light = part(out);
                let mix = |below: f32, above: f32| below + (above - below) * light;
                (red, green, blue) = (
                    mix(red, GREEN[0]),
                    mix(green, GREEN[1]),
                    mix(blue, GREEN[2]),
                );
                solid = solid.max(light * 255.0);
            }
            bytes.extend([red, green, blue, solid].map(|n| n.round() as u8));
        }
    }
    bytes
}

impl Logo {
    /// The average of everything that this pixel covers when the logo has `size` pixels.
    fn average(&self, x: usize, y: usize, size: usize) -> [f32; 4] {
        let range = |at: usize| {
            let first = at * self.size / size;
            first..((at + 1) * self.size / size).clamp(first + 1, self.size.max(first + 1))
        };
        let (pixels, _) = self.bytes.as_chunks::<4>();
        let mut sum = [0.0; 4];
        let mut count = 0.0_f32;
        for row in range(y) {
            for column in range(x) {
                let Some(pixel) = pixels.get(row * self.size + column) else {
                    continue;
                };
                let [red, green, blue, solid] = pixel.map(f32::from);
                for (sum, n) in sum.iter_mut().zip([red, green, blue, 1.0]) {
                    *sum += n * solid;
                }
                count += 1.0;
            }
        }
        let [red, green, blue, solid] = sum;
        let colour = [red, green, blue].map(|n| n / solid.max(1.0));
        [colour[0], colour[1], colour[2], solid / count.max(1.0)]
    }
}

/// `None` if there is nothing in the picture.
fn read(file: &[u8]) -> Result<Option<Logo>, DecodingError> {
    let mut file = WebPDecoder::new(Cursor::new(file))?;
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
    fn the_logos_are_there_and_have_no_empty_edges() {
        for file in [LARGE, SMALL] {
            let logo = read(file).unwrap().unwrap();
            assert!((300..2000).contains(&logo.size), "{}", logo.size);
            let (pixels, _) = logo.bytes.as_chunks::<4>();
            assert_eq!(pixels.len(), logo.size * logo.size);
            let column = |x: usize| pixels.iter().skip(x).step_by(logo.size).any(|p| p[3] > 8);
            let row = |y: usize| {
                pixels[y * logo.size..][..logo.size]
                    .iter()
                    .any(|p| p[3] > 8)
            };
            let last = logo.size - 1;
            assert!(column(0) && column(last) || row(0) && row(last));
        }
    }

    #[test]
    fn the_light_can_be_seen_in_every_size() {
        for size in [1, 15, 16, 22, 64, 256, 1000] {
            let (dark, lit) = (icon(size, false), icon(size, true));
            assert_eq!((dark.len(), lit.len()), (size * size * 4, size * size * 4));
            if size > 4 {
                let at = (size * size * 3 / 4 + size * 3 / 4) / size * size + size * 3 / 4;
                assert_eq!(lit[at * 4..at * 4 + 4], [16, 185, 129, 255], "{size}");
                assert_ne!(dark, lit);
            }
        }
        assert!(icon(0, true).is_empty());
    }
}
