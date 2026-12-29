//! Where a window goes that gets the size of a picture.

/// A part of the desktop, in whatever unit the desktop counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Place {
    /// Where this window goes to show a picture of this size. It keeps its middle, but stays
    /// inside of `free`. If the picture is too large for that, it gets smaller and keeps its
    /// shape. `frame` is what the window has around the picture, in both directions; it
    /// counts as a part of the window here.
    pub fn around(self, picture: (u32, u32), frame: (i32, i32), free: Self) -> Self {
        let (width, height) = (f64::from(picture.0.max(1)), f64::from(picture.1.max(1)));
        let room = |free: i32, frame: i32| f64::from(free.saturating_sub(frame).max(1));
        let part = (room(free.width, frame.0) / width).min(room(free.height, frame.1) / height);
        let part = part.min(1.0);
        let size = |v: f64, frame: i32| ((v * part).round() as i32).max(1).saturating_add(frame);
        let (width, height) = (size(width, frame.0), size(height, frame.1));
        let start = |at: i32, now: i32, new: i32, from: i32, all: i32| {
            let same_middle = i64::from(at) + (i64::from(now) - i64::from(new)) / 2;
            let last = i64::from(from) + i64::from(all) - i64::from(new);
            same_middle.min(last).max(from.into()) as i32
        };
        Self {
            x: start(self.x, self.width, width, free.x, free.width),
            y: start(self.y, self.height, height, free.y, free.height),
            width,
            height,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn place(x: i32, y: i32, width: i32, height: i32) -> Place {
        Place {
            x,
            y,
            width,
            height,
        }
    }

    const FREE: Place = place(0, 0, 5120, 1416);

    #[test]
    fn a_picture_that_fits_gets_its_exact_size() {
        let now = place(1000, 200, 1000, 700);
        assert_eq!(
            now.around((1920, 1080), (0, 0), FREE),
            place(540, 10, 1920, 1080)
        );
        assert_eq!(
            now.around((800, 600), (16, 39), FREE),
            place(1092, 230, 816, 639)
        );
        // At an edge, it moves as far as needed.
        let corner = place(4900, 1300, 200, 100);
        assert_eq!(
            corner.around((1920, 1080), (0, 0), FREE),
            place(3200, 336, 1920, 1080)
        );
        // A monitor to the left of the main one.
        let left = place(-2560, 0, 2560, 1440);
        assert_eq!(
            place(-2600, -50, 100, 100).around((1280, 720), (0, 0), left),
            place(-2560, 0, 1280, 720)
        );
    }

    #[test]
    fn a_larger_one_keeps_its_shape() {
        let now = place(0, 0, 1000, 700);
        assert_eq!(
            now.around((3840, 2160), (0, 0), FREE),
            place(0, 0, 2517, 1416)
        );
        assert_eq!(
            now.around((1920, 1200), (16, 39), place(0, 0, 1920, 1152)),
            place(0, 0, 1797, 1152)
        );
    }

    #[test]
    fn nothing_makes_it_fail() {
        let numbers = [i32::MIN, -1, 0, 1, 5000, i32::MAX];
        for a in numbers {
            for b in numbers {
                let odd = place(a, b, b, a);
                for picture in [(0, 0), (u32::MAX, 1), (1920, 1080)] {
                    odd.around(picture, (0, 0), place(b, a, a, b));
                    odd.around(picture, (16, 39), odd);
                }
            }
        }
    }
}
