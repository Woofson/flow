//! Turns the pointer pictures of Windows into ordinary ones with opacity.

const CLEAR: [u8; 4] = [0; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];
const WHITE: [u8; 4] = [255; 4];

/// `mask` and `colour` are blue, green, red and opacity for every pixel. The mask says where
/// the desktop shines through. Returns red, green, blue and opacity.
///
/// Old pointers, such as the one for text, can also invert what is below them. Only the
/// screen itself can do that, so those parts become black with a white edge.
pub fn blend(mask: &[u8], colour: &[u8], width: usize) -> Vec<u8> {
    let (mask, _) = mask.as_chunks::<4>();
    let (colour, _) = colour.as_chunks::<4>();
    // Without any opacity, it is an old one that has only the mask.
    if colour.iter().any(|pixel| pixel[3] != 0) {
        return colour
            .iter()
            .flat_map(|[b, g, r, a]| [*r, *g, *b, *a])
            .collect();
    }
    let inverts = |at: usize| mask[at][0] != 0 && colour[at][..3] != [0; 3];
    let count = mask.len().min(colour.len());
    let beside = |at: usize| {
        let (x, y) = ((at % width) as isize, (at / width) as isize);
        (-1..=1).any(|dy| {
            (-1..=1).any(|dx| {
                let (x, y) = (x + dx, y + dy);
                let at = y * width as isize + x;
                (0..width as isize).contains(&x)
                    && (0..count as isize).contains(&at)
                    && inverts(at as usize)
            })
        })
    };
    let pixel = |at: usize| {
        let [b, g, r, _] = colour[at];
        match mask[at][0] {
            0 => [r, g, b, 255],
            _ if inverts(at) => BLACK,
            _ if beside(at) => WHITE,
            _ => CLEAR,
        }
    };
    (0..count).flat_map(pixel).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: [u8; 4] = [255, 255, 255, 0];
    const OFF: [u8; 4] = [0; 4];

    #[test]
    fn new_pointers_keep_their_opacity() {
        let seen = blend(&[OFF, ON].concat(), &[1, 2, 3, 128, 0, 0, 0, 0], 2);
        assert_eq!(seen, [3, 2, 1, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn old_pointers_get_theirs_from_the_mask() {
        // Black, white, and nothing.
        let seen = blend(&[OFF, OFF, ON].concat(), &[OFF, ON, OFF].concat(), 3);
        assert_eq!(seen, [BLACK, WHITE, CLEAR].concat());
    }

    #[test]
    fn parts_that_invert_can_be_seen_everywhere() {
        let mut colour = [OFF; 15];
        colour[7] = ON;
        let seen = blend(&[ON; 15].concat(), &colour.concat(), 5);
        let (pixels, _) = seen.as_chunks::<4>();
        for (at, pixel) in pixels.iter().enumerate() {
            let wanted = match at {
                7 => BLACK,
                1..=3 | 6 | 8 | 11..=13 => WHITE,
                _ => CLEAR,
            };
            assert_eq!(*pixel, wanted, "{at}");
        }
    }

    #[test]
    fn strange_sizes_do_no_harm() {
        assert!(blend(&[], &[], 32).is_empty());
        assert_eq!(blend(&ON, &[ON; 9].concat(), 3).len(), 4);
    }
}
