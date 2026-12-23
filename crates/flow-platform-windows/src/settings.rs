//! The settings file of Virtual Display Driver.
//!
//! The driver reads it when the device starts. Only the two lists of sizes and
//! refresh rates are replaced, so other settings, such as which graphics card to
//! use, stay as they are.

use flow_core::display::DisplayMode;

/// Far more than the real file, which is about 8 kB.
pub const MAX_LENGTH: u64 = 1 << 20;

/// Returns the settings with `mode` as the only mode on offer. The error names
/// the element that is missing or there twice.
pub fn with_only_mode(settings: &str, mode: DisplayMode) -> Result<String, &'static str> {
    let (width, height, hz) = (mode.width(), mode.height(), mode.refresh_hz());
    let settings = replace_content(
        settings,
        "<global>",
        "</global>",
        &format!("\n        <g_refresh_rate>{hz}</g_refresh_rate>\n    "),
    )?;
    replace_content(
        &settings,
        "<resolutions>",
        "</resolutions>",
        &format!(
            "\n        <resolution>\n            <width>{width}</width>\n            \
             <height>{height}</height>\n            <refresh_rate>{hz}</refresh_rate>\n        \
             </resolution>\n    "
        ),
    )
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

    #[test]
    fn only_the_asked_mode_is_left() {
        let mode = "1280x720@75".parse().unwrap();
        let new = with_only_mode(FILE, mode).unwrap();
        assert_eq!(new.matches("<g_refresh_rate>").count(), 1);
        assert_eq!(new.matches("<resolution>").count(), 1);
        for part in [
            "<g_refresh_rate>75</g_refresh_rate>",
            "<width>1280</width>",
            "<height>720</height>",
            "<refresh_rate>75</refresh_rate>",
            "<friendlyname>Card</friendlyname>",
            "<logging/>",
        ] {
            assert!(new.contains(part), "{part} is missing in {new}");
        }
        assert_eq!(with_only_mode(&new, mode).unwrap(), new);
    }

    #[test]
    fn unexpected_files_are_refused() {
        let mode = "1920x1080@60".parse().unwrap();
        assert_eq!(with_only_mode("", mode), Err("<global>"));
        let cut = FILE.split("</resolutions>").next().unwrap();
        assert_eq!(with_only_mode(cut, mode), Err("<resolutions>"));
        assert_eq!(with_only_mode(&FILE.repeat(2), mode), Err("<global>"));
    }
}
