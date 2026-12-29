//! Virtual displays: the size and refresh rate, and what a platform must provide.

use std::{fmt, str::FromStr};

use flow_proto::control::Mode;

/// Size and refresh rate of a display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    width: u32,
    height: u32,
    refresh_hz: u32,
}

/// Why a [`DisplayMode`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeError {
    /// The text is not `WIDTHxHEIGHT@HZ`.
    Format,
    /// Sizes must be even and between 128x128 and 8192x8192.
    Size,
    /// The refresh rate must be between 1 and 500 Hz.
    Refresh,
}

impl fmt::Display for ModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Format => "expected WIDTHxHEIGHT@HZ, for example 1920x1080@120",
            Self::Size => "width and height must be even and between 128 and 8192",
            Self::Refresh => "the refresh rate must be between 1 and 500 Hz",
        })
    }
}

impl std::error::Error for ModeError {}

impl DisplayMode {
    pub fn new(width: u32, height: u32, refresh_hz: u32) -> Result<Self, ModeError> {
        let size_ok = |v: u32| (128..=8192).contains(&v) && v.is_multiple_of(2);
        if !size_ok(width) || !size_ok(height) {
            return Err(ModeError::Size);
        }
        if !(1..=500).contains(&refresh_hz) {
            return Err(ModeError::Refresh);
        }
        Ok(Self {
            width,
            height,
            refresh_hz,
        })
    }

    pub fn width(self) -> u32 {
        self.width
    }

    pub fn height(self) -> u32 {
        self.height
    }

    pub fn refresh_hz(self) -> u32 {
        self.refresh_hz
    }
}

impl TryFrom<Mode> for DisplayMode {
    type Error = ModeError;

    fn try_from(mode: Mode) -> Result<Self, ModeError> {
        let [width, height, hz] = [mode.width, mode.height, mode.refresh_hz].map(u32::from);
        Self::new(width, height, hz)
    }
}

impl fmt::Display for DisplayMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}@{}", self.width, self.height, self.refresh_hz)
    }
}

impl FromStr for DisplayMode {
    type Err = ModeError;

    fn from_str(text: &str) -> Result<Self, ModeError> {
        fn number(text: &str) -> Result<u32, ModeError> {
            // Digits only: `parse` alone would also accept a leading plus sign.
            if text.is_empty() || text.len() > 5 || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ModeError::Format);
            }
            text.parse().map_err(|_| ModeError::Format)
        }
        let (size, refresh) = text.split_once('@').ok_or(ModeError::Format)?;
        let (width, height) = size.split_once('x').ok_or(ModeError::Format)?;
        Self::new(number(width)?, number(height)?, number(refresh)?)
    }
}

/// Creates virtual displays on one platform.
pub trait DisplayBackend {
    type Display: VirtualDisplay<Error = Self::Error>;
    type Error: std::error::Error;

    /// Removes displays that an earlier run left behind, for example after a
    /// hard kill. Displays of a program that is still running are kept.
    /// Returns the names of the removed displays.
    fn remove_leftovers(&self) -> Result<Vec<String>, Self::Error>;

    /// Creates a display and waits until it is ready.
    fn create(&self, mode: DisplayMode) -> Result<Self::Display, Self::Error>;
}

/// A virtual display. Dropping it must remove it, so that a normal exit and a
/// panic both clean up.
pub trait VirtualDisplay {
    type Error: std::error::Error;

    fn name(&self) -> &str;

    /// Removes the display and reports whether that worked. Safe to call twice.
    fn remove(&mut self) -> Result<(), Self::Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_round_trips() {
        let mode: DisplayMode = "1920x1080@120".parse().unwrap();
        assert_eq!(mode, DisplayMode::new(1920, 1080, 120).unwrap());
        assert_eq!(mode.to_string(), "1920x1080@120");
    }

    #[test]
    fn bad_text_is_refused() {
        for text in [
            "",
            "1920x1080",
            "1920@120",
            "x@",
            "+1920x1080@120",
            "1920x1080@120 ",
            "1920x1080@120@1",
            "999999999999x1080@60",
            "1920X1080@60",
        ] {
            assert_eq!(
                text.parse::<DisplayMode>(),
                Err(ModeError::Format),
                "{text}"
            );
        }
    }

    #[test]
    fn limits_are_enforced() {
        assert_eq!(DisplayMode::new(0, 1080, 60), Err(ModeError::Size));
        assert_eq!(DisplayMode::new(1921, 1080, 60), Err(ModeError::Size));
        assert_eq!(DisplayMode::new(1920, 8194, 60), Err(ModeError::Size));
        assert_eq!(DisplayMode::new(1920, 1080, 0), Err(ModeError::Refresh));
        assert_eq!(DisplayMode::new(1920, 1080, 501), Err(ModeError::Refresh));
    }
}
