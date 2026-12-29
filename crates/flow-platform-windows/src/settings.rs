//! The settings file of Virtual Display Driver.
//!
//! The driver reads it when the device starts. Only the two lists of sizes and
//! refresh rates are replaced, so other settings, such as which graphics card to
//! use, stay as they are.

use flow_core::display::DisplayMode;

/// Far more than the real file, which is about 8 kB.
pub const MAX_LENGTH: u64 = 1 << 20;

/// The driver from December 2026 takes 50. With one more, it crashes (measured on Viggen).
const MOST: usize = 48;

/// Sizes of real monitors, and those that games expect.
const COMMON: [(u32, u32); 24] = [
    (1280, 720),
    (1366, 768),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
    (3840, 2160),
    (1280, 800),
    (1440, 900),
    (1680, 1050),
    (1920, 1200),
    (2560, 1600),
    (2880, 1800),
    (2560, 1080),
    (3440, 1440),
    (3840, 1600),
    (3840, 1080),
    (5120, 1440),
    (800, 600),
    (1024, 768),
    (1280, 1024),
    (1600, 1200),
    (1920, 1280),
    (2256, 1504),
    (1080, 1920),
];
/// With these, there is something close to every window.
const WIDTHS: [u32; 7] = [1000, 1200, 1440, 1700, 2100, 2560, 3000];
const HEIGHTS: [u32; 3] = [900, 1100, 1300];

/// The modes that the display offers during a session that begins with `first`. All have
/// the same refresh rate.
pub fn offered(first: DisplayMode) -> Vec<DisplayMode> {
    let windows = HEIGHTS.iter().flat_map(|h| WIDTHS.map(|w| (w, *h)));
    let mut all = vec![first];
    for (width, height) in COMMON.into_iter().chain(windows) {
        if let Ok(mode) = DisplayMode::new(width, height, first.refresh_hz())
            && !all.contains(&mode)
        {
            all.push(mode);
        }
    }
    all.truncate(MOST);
    all
}

/// The one of these that looks most like `wanted`, whatever its refresh rate.
pub fn nearest(offered: &[DisplayMode], wanted: DisplayMode) -> Option<DisplayMode> {
    let far = |a: u32, b: u32| (f64::from(a) / f64::from(b)).ln().abs();
    let far = |mode: &DisplayMode| {
        far(mode.width(), wanted.width()) + far(mode.height(), wanted.height())
    };
    let nearest = offered.iter().min_by(|a, b| far(a).total_cmp(&far(b)));
    nearest.copied()
}

/// Returns the settings with only these modes on offer, which have the same refresh rate.
/// The error names the element that is missing or there twice.
pub fn with_modes(settings: &str, modes: &[DisplayMode]) -> Result<String, &'static str> {
    let hz = modes.first().ok_or("a mode")?.refresh_hz();
    let settings = replace_content(
        settings,
        "<global>",
        "</global>",
        &format!("\n        <g_refresh_rate>{hz}</g_refresh_rate>\n    "),
    )?;
    let mode = |mode: &DisplayMode| {
        let (width, height, hz) = (mode.width(), mode.height(), mode.refresh_hz());
        format!(
            "\n        <resolution>\n            <width>{width}</width>\n            \
             <height>{height}</height>\n            <refresh_rate>{hz}</refresh_rate>\n        \
             </resolution>"
        )
    };
    let modes: String = modes.iter().map(mode).collect();
    let modes = format!("{modes}\n    ");
    replace_content(&settings, "<resolutions>", "</resolutions>", &modes)
}

fn replace_content(
    text: &str,
    open: &'static str,
    close: &str,
    content: &str,
) -> Result<String, &'static str> {
    let (before, rest) = text.split_once(open).ok_or(open)?;
    let (_, after) = rest.split_once(close).ok_or(open)?;
    if after.contains(open) || after.contains(close) {
        return Err(open);
    }
    Ok(format!("{before}{open}{content}{close}{after}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "<vdd_settings>\n    <gpu>\n        <friendlyname>Card</friendlyname>\n    \
        </gpu>\n    <global>\n        <g_refresh_rate>60</g_refresh_rate>\n        \
        <g_refresh_rate>240</g_refresh_rate>\n    </global>\n    <resolutions>\n        \
        <resolution><width>3840</width></resolution>\n    </resolutions>\n    <logging/>\n\
        </vdd_settings>\n";

    fn mode(text: &str) -> DisplayMode {
        text.parse().unwrap()
    }

    #[test]
    fn only_the_given_modes_are_left() {
        let modes = [mode("1280x720@75"), mode("1000x700@75")];
        let new = with_modes(FILE, &modes).unwrap();
        assert_eq!(new.matches("<g_refresh_rate>").count(), 1);
        assert_eq!(new.matches("<resolution>").count(), 2);
        for part in [
            "<g_refresh_rate>75</g_refresh_rate>",
            "<width>1280</width>",
            "<height>720</height>",
            "<width>1000</width>",
            "<refresh_rate>75</refresh_rate>",
            "<friendlyname>Card</friendlyname>",
            "<logging/>",
        ] {
            assert!(new.contains(part), "{part} is missing in {new}");
        }
        assert_eq!(with_modes(&new, &modes).unwrap(), new);
    }

    #[test]
    fn unexpected_files_are_refused() {
        let modes = [mode("1920x1080@60")];
        assert_eq!(with_modes("", &modes), Err("<global>"));
        let cut = FILE.split("</resolutions>").next().unwrap();
        assert_eq!(with_modes(cut, &modes), Err("<resolutions>"));
        assert_eq!(with_modes(&FILE.repeat(2), &modes), Err("<global>"));
        assert!(with_modes(FILE, &[]).is_err());
    }

    #[test]
    fn the_first_mode_is_always_on_offer_and_the_others_fit() {
        for first in ["1234x778@60", "1920x1080@144", "8192x8192@500"] {
            let all = offered(mode(first));
            assert_eq!(all[0], mode(first));
            assert!(all.len() > 40 && all.len() <= MOST, "{}", all.len());
            assert!(all.iter().all(|m| m.refresh_hz() == all[0].refresh_hz()));
            let mut seen: Vec<_> = all.iter().map(ToString::to_string).collect();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), all.len());
            // All common ones, whatever the first one is.
            for (width, height) in COMMON {
                let common = DisplayMode::new(width, height, all[0].refresh_hz());
                assert!(all.contains(&common.unwrap()));
            }
        }
    }

    #[test]
    fn the_nearest_mode_looks_like_the_wanted_one() {
        let all = offered(mode("1234x778@60"));
        for (wanted, expected) in [
            ("1234x778@60", "1234x778@60"),
            ("5120x1440@240", "5120x1440@60"),
            ("1910x1070@60", "1920x1080@60"),
            ("128x128@60", "800x600@60"),
            ("8192x8192@60", "3840x2160@60"),
        ] {
            assert_eq!(
                nearest(&all, mode(wanted)),
                Some(mode(expected)),
                "{wanted}"
            );
        }
        assert_eq!(nearest(&[], mode("800x600@60")), None);
        // How well it fits windows between the smallest and a large one.
        for width in (1000..=3440).step_by(20) {
            for height in (800..=1440).step_by(20) {
                let wanted = DisplayMode::new(width, height, 60).unwrap();
                let found = nearest(&all, wanted).unwrap();
                let off = |a: u32, b: u32| (f64::from(a) / f64::from(b) - 1.0).abs();
                let (x, y) = (off(found.width(), width), off(found.height(), height));
                assert!(x < 0.2 && y < 0.2, "{wanted} becomes {found}");
            }
        }
    }
}
