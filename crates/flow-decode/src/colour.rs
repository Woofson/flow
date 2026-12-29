//! Turning the brightness and colour differences of video back into red, green and blue.

/// The standard that the video was made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standard {
    Bt601,
    Bt709,
    Bt2020,
}

/// For red, green and blue: what to multiply brightness, blue difference, red difference
/// and 1 with. Full range uses all values, limited range leaves some out at both ends.
pub fn rows(standard: Standard, full_range: bool) -> [[f32; 4]; 3] {
    let (red, blue): (f32, f32) = match standard {
        Standard::Bt601 => (0.299, 0.114),
        Standard::Bt709 => (0.2126, 0.0722),
        Standard::Bt2020 => (0.2627, 0.0593),
    };
    let green = 1.0 - red - blue;
    let (black, luma, chroma) = if full_range {
        (0.0, 1.0, 1.0)
    } else {
        (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0)
    };
    let row = |from_blue: f32, from_red: f32| {
        let (from_blue, from_red) = (from_blue * chroma, from_red * chroma);
        let middle = 128.0 / 255.0;
        let rest = -black * luma - middle * (from_blue + from_red);
        [luma, from_blue, from_red, rest]
    };
    [
        row(0.0, 2.0 * (1.0 - red)),
        row(
            -2.0 * (1.0 - blue) * blue / green,
            -2.0 * (1.0 - red) * red / green,
        ),
        row(2.0 * (1.0 - blue), 0.0),
    ]
}

/// Where a picture goes so that all of it is visible and nothing is stretched: x, y,
/// width and height.
pub fn fit(picture: (u32, u32), screen: (u32, u32)) -> [f32; 4] {
    let (width, height) = (screen.0 as f32, screen.1 as f32);
    // Pictures have an even size and windows do not. Making a picture larger by one pixel
    // would only blur it.
    let nearly = |a: u32, b: u32| b.checked_sub(a).is_some_and(|more| more <= 1);
    let scale = if nearly(picture.0, screen.0) && nearly(picture.1, screen.1) {
        1.0
    } else {
        (width / picture.0.max(1) as f32).min(height / picture.1.max(1) as f32)
    };
    // Whole pixels, so that a picture of the screen's size stays sharp.
    let (w, h) = (
        (picture.0 as f32 * scale).round(),
        (picture.1 as f32 * scale).round(),
    );
    [
        ((width - w) / 2.0).floor(),
        ((height - h) / 2.0).floor(),
        w,
        h,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_that_nearly_fit_stay_sharp() {
        assert_eq!(fit((1000, 700), (1001, 701)), [0.0, 0.0, 1000.0, 700.0]);
        assert_eq!(fit((1000, 700), (1000, 700)), [0.0, 0.0, 1000.0, 700.0]);
        assert_eq!(fit((1000, 700), (999, 701))[2], 999.0);
        assert_eq!(fit((1000, 700), (2000, 1400)), [0.0, 0.0, 2000.0, 1400.0]);
    }

    fn rgb(standard: Standard, full: bool, ycc: [f32; 3]) -> [i32; 3] {
        let [y, b, r] = ycc.map(|v| v / 255.0);
        rows(standard, full).map(|row| {
            let value = row[0] * y + row[1] * b + row[2] * r + row[3];
            (value * 255.0).round() as i32
        })
    }

    #[test]
    fn known_colours_come_out_right() {
        for standard in [Standard::Bt601, Standard::Bt709, Standard::Bt2020] {
            assert_eq!(rgb(standard, false, [16.0, 128.0, 128.0]), [0; 3]);
            assert_eq!(rgb(standard, false, [235.0, 128.0, 128.0]), [255; 3]);
            assert_eq!(rgb(standard, true, [0.0, 128.0, 128.0]), [0; 3]);
            assert_eq!(rgb(standard, true, [255.0, 128.0, 128.0]), [255; 3]);
        }
        let near = |a: [i32; 3], b: [i32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 2);
        // Pure red and blue, as the standards round them.
        let red = rgb(Standard::Bt601, false, [81.0, 90.0, 240.0]);
        assert!(near(red, [255, 0, 0]), "{red:?}");
        let blue = rgb(Standard::Bt709, false, [32.0, 240.0, 118.0]);
        assert!(near(blue, [0, 0, 255]), "{blue:?}");
    }

    #[test]
    fn pictures_fit_without_stretching() {
        assert_eq!(fit((1920, 1080), (1920, 1080)), [0.0, 0.0, 1920.0, 1080.0]);
        assert_eq!(
            fit((1920, 1080), (5120, 1440)),
            [1280.0, 0.0, 2560.0, 1440.0]
        );
        assert_eq!(fit((1920, 1080), (960, 1000)), [0.0, 230.0, 960.0, 540.0]);
    }
}
