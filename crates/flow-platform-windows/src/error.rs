use std::{fmt, io};

/// Why something on Windows failed.
#[derive(Debug)]
pub enum Error {
    /// Virtual Display Driver is not installed.
    NoDriver,
    /// Switching the display on or off needs administrator rights.
    NotAdministrator,
    /// Another Remote Flow host is using the virtual display.
    InUse,
    /// The virtual display is on, but Remote Flow did not switch it on.
    AlreadyOn,
    /// The driver's settings file is not as expected near this element.
    Settings(&'static str),
    /// The display did not get into this state in time.
    Timeout(&'static str),
    /// Windows refused something about the device, with its error number.
    Device(&'static str, u32),
    /// Windows refused something about the screens, with its error number.
    Screens(&'static str, u32),
    /// There is no screen with this name.
    NoScreen(String),
    /// The desktop of this user is on no screen.
    NoDesktop,
    /// Pictures of this size cannot be sent.
    Size(u32, u32),
    /// The captured screen is gone.
    Ended,
    /// The captured screen changed its size.
    Changed,
    /// Capturing or drawing failed.
    Graphics(&'static str, windows::core::Error),
    /// The helper that cleans up after a crash did not start.
    Guard,
    /// The manager of the installed host could not do something, and why.
    Manager(String),
    Io(io::Error),
}

impl Error {
    /// Whether this can be because the screens are changing at the moment.
    pub fn may_pass(&self) -> bool {
        matches!(
            self,
            Self::Screens(..) | Self::Timeout(_) | Self::NoScreen(_) | Self::NoDesktop
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDriver => f.write_str("Virtual Display Driver is not installed"),
            Self::NotAdministrator => f.write_str("the virtual display needs administrator rights"),
            Self::InUse => f.write_str("another Remote Host is using the virtual display"),
            Self::AlreadyOn => f.write_str(
                "the virtual display is already on, and not because of Remote Host; \
                 disable \"Virtual Display Driver\" in Device Manager first",
            ),
            Self::Settings(element) => {
                write!(f, "unexpected display driver settings near {element}")
            }
            Self::Timeout(state) => write!(f, "the display was not {state} in time"),
            Self::Device(what, code) => write!(f, "cannot {what} the display device: error {code}"),
            Self::Screens(what, code) => write!(f, "cannot {what} the screens: error {code}"),
            Self::NoScreen(name) => write!(f, "there is no screen {name}"),
            Self::NoDesktop => f.write_str("no screen shows the desktop of this user"),
            Self::Size(width, height) => write!(
                f,
                "the screen has {width}x{height} pixels, and only even numbers from 128 to \
                 8192 work"
            ),
            Self::Ended => f.write_str("the captured screen is gone"),
            Self::Changed => f.write_str("the captured screen changed its size"),
            Self::Graphics(what, e) => write!(f, "cannot {what}: {e}"),
            Self::Guard => f.write_str("the helper that cleans up after a crash did not start"),
            Self::Manager(why) => f.write_str(why),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
