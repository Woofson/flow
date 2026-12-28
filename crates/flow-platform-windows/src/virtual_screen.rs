//! A virtual display through Virtual Display Driver.
//!
//! The driver has one device, which is switched on for a session and off again
//! afterwards. While it is on, it is the only screen: a slower screen next to it
//! would slow the whole desktop down (`docs/adr/0002-windows-capture-path.md`).
//!
//! A lock file shows that a host is running. Windows releases the lock when the
//! program ends in any way. A second file, the marker, shows that Remote Flow
//! switched the display on, so a display that someone else uses is left alone.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use flow_core::display::{DisplayBackend, DisplayMode, VirtualDisplay};

use crate::{
    Error, controls,
    device::Device,
    guard::{self, Guard},
    layout::{self, Layout, Screen},
    settings, sound,
};

/// Where the driver looks for its settings, unless the registry says otherwise.
const SETTINGS: &str = r"C:\VirtualDisplayDriver\vdd_settings.xml";
const DRIVER_NAME: &str = "the virtual display";
const WAIT: Duration = Duration::from_secs(10);

/// Switches the virtual display on and off.
pub struct VirtualScreenBackend {
    directory: PathBuf,
    guard: fn() -> io::Result<Command>,
}

impl VirtualScreenBackend {
    /// `guard` gives the command for a helper process that calls [`Self::guard`].
    pub fn new(guard: fn() -> io::Result<Command>) -> Result<Self, Error> {
        let data = std::env::var_os("ProgramData")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "ProgramData is not set"))?;
        let directory = Path::new(&data).join("remote-flow");
        fs::create_dir_all(&directory)?;
        Ok(Self { directory, guard })
    }

    /// Waits until the host that started this process ends, and cleans up if it
    /// did not do so itself.
    pub fn guard(&self) -> Result<(), Error> {
        if !guard::host_was_lost()? {
            return Ok(());
        }
        // Windows keeps them held after the program that pressed them is gone.
        controls::release_everything();
        // Windows can take a moment to release the lock. A lock that stays taken
        // belongs to a new host, which has cleaned up before starting.
        let start = Instant::now();
        loop {
            let result = self.clean_up();
            if matches!(result, Ok(Some(_))) || start.elapsed() > WAIT {
                return result.map(|_| ());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Returns `None` if a running host has the lock.
    fn lock(&self) -> Result<Option<File>, Error> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.directory.join("display.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    fn marker(&self) -> PathBuf {
        self.directory.join("display.on")
    }

    /// Switches off a display that an earlier run left on. Returns whether there
    /// was one, or `None` if a running host has the lock.
    fn clean_up(&self) -> Result<Option<bool>, Error> {
        let Some(_lock) = self.lock()? else {
            return Ok(None);
        };
        if !self.marker().exists() {
            sound::restore_leftovers(false);
            return Ok(Some(false));
        }
        let device = Device::find()?;
        let was_on = device.is_on()?;
        if was_on {
            device.switch_off()?;
            // Windows goes back to the other screens by itself. Asking for them
            // is only a second try.
            if wait_for("removed", || Ok(real_screens()?.is_some())).is_err() {
                layout::apply_remembered()?;
                wait_for("removed", || Ok(real_screens()?.is_some()))?;
            }
        }
        fs::remove_file(self.marker())?;
        sound::restore_leftovers(true);
        Ok(Some(was_on))
    }
}

impl DisplayBackend for VirtualScreenBackend {
    type Display = VirtualScreen;
    type Error = Error;

    fn remove_leftovers(&self) -> Result<Vec<String>, Error> {
        let removed = self.clean_up()? == Some(true);
        Ok(removed.then(|| DRIVER_NAME.into()).into_iter().collect())
    }

    fn create(&self, mode: DisplayMode) -> Result<VirtualScreen, Error> {
        let lock = self.lock()?.ok_or(Error::InUse)?;
        let device = Device::find()?;
        if device.is_on()? {
            return Err(Error::AlreadyOn);
        }
        let before = Layout::current()?;
        let screens_before = before.screens()?;
        write_settings(Path::new(SETTINGS), mode)?;
        let guard = Guard::start((self.guard)()?)?;
        // Built before the display is on, so every error below switches it off.
        let mut display = VirtualScreen {
            device,
            before,
            screens_before,
            marker: self.marker(),
            name: String::new(),
            removed: false,
            _lock: lock,
            guard,
        };
        File::create(&display.marker)?;
        display.device.switch_on()?;
        wait_for("ready", || {
            let screens = Layout::current()?.screens()?;
            Ok(screens.iter().any(Screen::is_virtual))
        })?;
        let (only, name) = Layout::current()?.only_virtual(mode)?;
        display.name = name;
        only.apply()?;
        wait_for("the only screen", || {
            let screens = Layout::current()?.screens()?;
            Ok(matches!(&screens[..], [s] if s.is_virtual() && s.has_mode(mode)))
        })?;
        Ok(display)
    }
}

/// The virtual display, which is the only screen until this value is dropped.
pub struct VirtualScreen {
    device: Device,
    before: Layout,
    screens_before: Vec<Screen>,
    marker: PathBuf,
    name: String,
    removed: bool,
    // Released before the guard sees that we are gone, because the guard needs it.
    _lock: File,
    guard: Guard,
}

impl VirtualDisplay for VirtualScreen {
    type Error = Error;

    /// The name that Windows gives the screen, such as `\\.\DISPLAY7`.
    fn name(&self) -> &str {
        &self.name
    }

    fn remove(&mut self) -> Result<(), Error> {
        if self.removed {
            return Ok(());
        }
        // The old screens first, so that the desktop always has one. If that
        // fails, switching the device off still brings them back.
        let _ = self.before.apply();
        if self.device.is_on()? {
            self.device.switch_off()?;
        }
        let restored = || Ok(Layout::current()?.screens()? == self.screens_before);
        if wait_for("removed", restored).is_err() {
            layout::apply_remembered()?;
            wait_for("replaced by the old screens", restored)?;
        }
        match fs::remove_file(&self.marker) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        self.removed = true;
        // Here and not where the sound ends, because it may hang, and because speakers in a
        // monitor are only back now.
        sound::restore_leftovers(true);
        self.guard.dismiss();
        Ok(())
    }
}

impl Drop for VirtualScreen {
    fn drop(&mut self) {
        // Nothing can be reported from here. If this fails, the guard tries again
        // once we are gone. Callers that want the error call `remove` first.
        let _ = self.remove();
    }
}

fn write_settings(path: &Path, mode: DisplayMode) -> Result<(), Error> {
    let mut old = String::new();
    let file = File::open(path)?;
    if file.metadata()?.len() > settings::MAX_LENGTH {
        return Err(Error::Settings("the end: the file is too long"));
    }
    file.take(settings::MAX_LENGTH).read_to_string(&mut old)?;
    let new = settings::with_only_mode(&old, mode).map_err(Error::Settings)?;
    if new != old {
        // Never leaves a half-written file behind.
        let temporary = path.with_extension("xml.new");
        fs::write(&temporary, new)?;
        fs::rename(&temporary, path)?;
    }
    Ok(())
}

/// The screens, if at least one is on and none of them is the virtual display.
fn real_screens() -> Result<Option<Vec<Screen>>, Error> {
    let screens = Layout::current()?.screens()?;
    let real = !screens.is_empty() && !screens.iter().any(Screen::is_virtual);
    Ok(real.then_some(screens))
}

/// Errors while waiting are normal: screens come and go at that moment.
fn wait_for(what: &'static str, done: impl Fn() -> Result<bool, Error>) -> Result<(), Error> {
    let start = Instant::now();
    loop {
        let last = done();
        if matches!(last, Ok(true)) {
            return Ok(());
        }
        if start.elapsed() > WAIT {
            return Err(last.err().unwrap_or(Error::Timeout(what)));
        }
        thread::sleep(Duration::from_millis(50));
    }
}
