//! Which screens are on, and where they are.

use flow_core::display::DisplayMode;
use windows::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_RATIONAL,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
        QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY,
        SDC_USE_DATABASE_CURRENT, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, POINTL},
};

use crate::Error;

/// Part of the monitor name that Virtual Display Driver reports.
const VIRTUAL_MONITOR: &str = "#MTT1337#";

/// Says that the details of a mode are not given. From `wingdi.h`; the bindings lack it.
const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = 0xffff_ffff;

/// The screens that are on, in the form that Windows takes back.
pub struct Layout {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

/// One screen that is on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Screen {
    /// Windows' lasting name for the monitor.
    pub monitor: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

impl Screen {
    pub fn is_virtual(&self) -> bool {
        self.monitor.to_ascii_uppercase().contains(VIRTUAL_MONITOR)
    }

    pub fn has_mode(&self, mode: DisplayMode) -> bool {
        (self.width, self.height) == (mode.width(), mode.height())
            && self.refresh_hz == mode.refresh_hz()
    }
}

impl Layout {
    /// Reads the current layout.
    pub fn current() -> Result<Self, Error> {
        // The number of screens can change between the two calls.
        for _ in 0..5 {
            let (mut paths, mut modes) = (0, 0);
            // SAFETY: both are valid for writing.
            let result = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes)
            };
            if result != ERROR_SUCCESS {
                return Err(Error::Screens("read", result.0));
            }
            let mut layout = Self {
                paths: vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize],
                modes: vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize],
            };
            // SAFETY: the counts are the lengths of the two buffers.
            let result = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut paths,
                    layout.paths.as_mut_ptr(),
                    &mut modes,
                    layout.modes.as_mut_ptr(),
                    None,
                )
            };
            if result == ERROR_SUCCESS {
                layout.paths.truncate(paths as usize);
                layout.modes.truncate(modes as usize);
                return Ok(layout);
            }
            if result != ERROR_INSUFFICIENT_BUFFER {
                return Err(Error::Screens("read", result.0));
            }
        }
        Err(Error::Screens("read", ERROR_INSUFFICIENT_BUFFER.0))
    }

    /// The screens in a fixed order, so that two layouts can be compared.
    pub fn screens(&self) -> Result<Vec<Screen>, Error> {
        let screens = self.paths.iter().map(|path| self.screen(path));
        let mut screens = screens.collect::<Result<Vec<_>, _>>()?;
        screens.sort();
        Ok(screens)
    }

    fn screen(&self, path: &DISPLAYCONFIG_PATH_INFO) -> Result<Screen, Error> {
        let mode = self.source_mode(path)?;
        let rate = path.targetInfo.refreshRate;
        Ok(Screen {
            monitor: monitor(path)?,
            x: mode.position.x,
            y: mode.position.y,
            width: mode.width,
            height: mode.height,
            refresh_hz: (rate.Numerator + rate.Denominator / 2)
                .checked_div(rate.Denominator)
                .unwrap_or(0),
        })
    }

    fn source_mode(
        &self,
        path: &DISPLAYCONFIG_PATH_INFO,
    ) -> Result<DISPLAYCONFIG_SOURCE_MODE, Error> {
        // SAFETY: without the "virtual mode" flag, Windows fills in the index.
        let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx };
        match self.modes.get(index as usize) {
            Some(mode) if mode.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE => {
                // SAFETY: the type says which part of the union is filled in.
                Ok(unsafe { mode.Anonymous.sourceMode })
            }
            _ => Err(Error::Screens("understand", 0)),
        }
    }

    /// The same layout with the virtual display as the only screen and in this mode, and
    /// the name that programs know that screen by.
    pub fn only_virtual(&self, wanted: DisplayMode) -> Result<(Self, String), Error> {
        for path in &self.paths {
            let screen = self.screen(path)?;
            if !screen.is_virtual() {
                continue;
            }
            // SAFETY: as in `source_mode`.
            let (source, target) = unsafe {
                (
                    path.sourceInfo.Anonymous.modeInfoIdx,
                    path.targetInfo.Anonymous.modeInfoIdx,
                )
            };
            let (Some(&source), Some(&target)) = (
                self.modes.get(source as usize),
                self.modes.get(target as usize),
            ) else {
                return Err(Error::Screens("understand", 0));
            };
            // The main screen, and so also the only one, has to be at 0,0.
            let mut mode = self.source_mode(path)?;
            mode.position = POINTL { x: 0, y: 0 };
            let mut path = *path;
            path.sourceInfo.Anonymous.modeInfoIdx = 0;
            path.targetInfo.Anonymous.modeInfoIdx = 1;
            let mut modes = vec![source, target];
            if !screen.has_mode(wanted) {
                // Windows starts a new screen at 1920x1080, even if that is not one of its
                // modes. Without the details of the signal, it finds those that fit.
                (mode.width, mode.height) = (wanted.width(), wanted.height());
                path.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                path.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
                    Numerator: wanted.refresh_hz(),
                    Denominator: 1,
                };
                modes.truncate(1);
            }
            modes[0].Anonymous.sourceMode = mode;
            let name = display_name(&path)?;
            let paths = vec![path];
            return Ok((Self { paths, modes }, name));
        }
        Err(Error::Timeout("found"))
    }

    /// Switches to this layout. Windows does not remember it.
    pub fn apply(&self) -> Result<(), Error> {
        let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
        // SAFETY: the binding passes the lengths of both lists along with them.
        applied(unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), flags) })
    }
}

/// Of the screen that programs know by this name.
pub(crate) fn refresh_rate(name: &str) -> Result<u32, Error> {
    let layout = Layout::current()?;
    for path in &layout.paths {
        if display_name(path)? == name {
            return Ok(layout.screen(path)?.refresh_hz);
        }
    }
    Err(Error::NoScreen(name.to_owned()))
}

/// Makes the virtual display the only screen, for a program that Windows does not let do
/// that at the moment. Only the one that has the screen may.
pub fn use_only_virtual(mode: DisplayMode) -> Result<(), Error> {
    Layout::current()?.only_virtual(mode)?.0.apply()
}

/// Switches to the layout that Windows remembers for the connected screens.
pub fn apply_remembered() -> Result<(), Error> {
    // SAFETY: this form takes no lists.
    applied(unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_USE_DATABASE_CURRENT) })
}

fn applied(result: i32) -> Result<(), Error> {
    match result {
        0 => Ok(()),
        code => Err(Error::Screens("change", code as u32)),
    }
}

fn monitor(path: &DISPLAYCONFIG_PATH_INFO) -> Result<String, Error> {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header is the first field of a struct of the size it gives.
    named(unsafe { DisplayConfigGetDeviceInfo((&raw mut name).cast()) })?;
    Ok(text(&name.monitorDevicePath))
}

fn display_name(path: &DISPLAYCONFIG_PATH_INFO) -> Result<String, Error> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header is the first field of a struct of the size it gives.
    named(unsafe { DisplayConfigGetDeviceInfo((&raw mut name).cast()) })?;
    Ok(text(&name.viewGdiDeviceName))
}

fn named(result: i32) -> Result<(), Error> {
    match result {
        0 => Ok(()),
        code => Err(Error::Screens("name", code as u32)),
    }
}

fn text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}
