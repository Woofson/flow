//! Switches the virtual display on for one host, and off again. Needs administrator rights.
//!
//! A lock file shows that a host is running. Windows releases the lock when the program
//! ends in any way. A second file, the marker, shows that this host switched the display
//! on, so a display that someone else uses is left alone.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use flow_core::display::DisplayMode;

use crate::{Error, device::Device, settings};

/// Where the driver looks for its settings, unless the registry says otherwise.
const SETTINGS: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";

/// The folder with the lock and the marker.
#[derive(Clone)]
pub struct Place(pub PathBuf);

impl Place {
    /// Returns `None` if a running host has the lock.
    pub(crate) fn lock(&self) -> Result<Option<File>, Error> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.0.join("display.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    pub(crate) fn marker(&self) -> PathBuf {
        self.0.join("display.on")
    }

    /// Switches off a display that an earlier run left on. Returns whether there was one,
    /// or `None` if a running host has the lock.
    pub fn clean_up(&self) -> Result<Option<bool>, Error> {
        let Some(_lock) = self.lock()? else {
            return Ok(None);
        };
        if !self.marker().exists() {
            return Ok(Some(false));
        }
        let device = Device::find()?;
        let was_on = device.is_on()?;
        if was_on {
            device.switch_off()?;
        }
        fs::remove_file(self.marker())?;
        Ok(Some(was_on))
    }
}

/// The virtual display, which is on until this value is dropped.
pub struct Powered {
    device: Device,
    marker: PathBuf,
    off: bool,
    _lock: File,
}

impl Powered {
    pub fn on(place: &Place, mode: DisplayMode) -> Result<Self, Error> {
        let lock = place.lock()?.ok_or(Error::InUse)?;
        let device = Device::find()?;
        if device.is_on()? {
            return Err(Error::AlreadyOn);
        }
        write_settings(Path::new(SETTINGS), mode)?;
        // Built before it is on, so an error switches it off.
        let powered = Self {
            device,
            marker: place.marker(),
            off: false,
            _lock: lock,
        };
        File::create(&powered.marker)?;
        powered.device.switch_on()?;
        Ok(powered)
    }

    pub fn off(&mut self) -> Result<(), Error> {
        if self.off {
            return Ok(());
        }
        if self.device.is_on()? {
            self.device.switch_off()?;
        }
        // Only now: the marker is what makes somebody try again.
        match fs::remove_file(&self.marker) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.off = true;
        Ok(())
    }
}

impl Drop for Powered {
    fn drop(&mut self) {
        // Nothing can be reported from here. The marker stays if this fails, so the next
        // run tries again.
        let _ = self.off();
    }
}

/// Whether the display is on, whoever did that.
pub fn is_on() -> Result<bool, Error> {
    Device::find()?.is_on()
}

fn write_settings(path: &Path, mode: DisplayMode) -> Result<(), Error> {
    let mut old = String::new();
    let file = File::open(path)?;
    if file.metadata()?.len() > settings::MAX_LENGTH {
        return Err(Error::Settings("the end: the file is too long"));
    }
    file.take(settings::MAX_LENGTH).read_to_string(&mut old)?;
    let new = settings::with_modes(&old, &settings::offered(mode)).map_err(Error::Settings)?;
    if new != old {
        // Never leaves a half-written file behind. Always a new one: others may write to
        // this folder, and could have left a link to something that is not theirs.
        let temporary = path.with_extension("xml.new");
        let _ = fs::remove_file(&temporary);
        File::create_new(&temporary)?.write_all(new.as_bytes())?;
        fs::rename(&temporary, path)?;
    }
    Ok(())
}
