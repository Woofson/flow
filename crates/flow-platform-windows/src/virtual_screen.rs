//! A virtual display through Virtual Display Driver.
//!
//! The driver has one device, which is switched on for a session and off again
//! afterwards. While it is on, it is the only screen: a slower screen next to it
//! would slow the whole desktop down (`docs/adr/0002-windows-capture-path.md`).
//!
//! A host that a user has started does this itself, with administrator rights. In the
//! installed host, the manager switches the display, and this part does the rest.

use std::{
    fs, io,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use flow_core::display::{DisplayBackend, DisplayMode, VirtualDisplay};
use windows::Win32::Foundation::ERROR_ACCESS_DENIED;

use crate::{
    Error, controls,
    desktop::{Lock, LockWatch},
    guard::{self, Guard},
    layout::{self, Layout, Screen},
    manager::{self, Manager, Question},
    power::{Place, Powered},
    settings, sound,
};

const DRIVER_NAME: &str = "the virtual display";
const WAIT: Duration = Duration::from_secs(10);

/// Switches the virtual display on and off.
pub struct VirtualScreenBackend {
    power: Power,
    /// `None` if nothing is left behind that somebody has to put back.
    guard: Option<fn() -> io::Result<Command>>,
}

/// Who switches the display.
enum Power {
    Own(Place),
    Manager(Manager),
}

/// The display while it is on.
enum Switch {
    Own(Powered),
    Manager(Manager),
}

impl Power {
    fn on(&self, mode: DisplayMode) -> Result<Switch, Error> {
        Ok(match self {
            Self::Own(place) => Switch::Own(Powered::on(place, mode)?),
            Self::Manager(manager) => {
                manager.ask(Question::On(mode))?;
                Switch::Manager(manager.clone())
            }
        })
    }
}

impl Switch {
    fn off(&mut self) -> Result<(), Error> {
        match self {
            Self::Own(powered) => powered.off(),
            Self::Manager(manager) => manager.ask(Question::Off),
        }
    }
}

impl VirtualScreenBackend {
    /// `guard` gives the command for a helper process that calls [`Self::guard`].
    pub fn new(guard: fn() -> io::Result<Command>) -> Result<Self, Error> {
        let data = std::env::var_os("ProgramData")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "ProgramData is not set"))?;
        let directory = Path::new(&data).join("remote-flow");
        fs::create_dir_all(&directory)?;
        let power = Power::Own(Place(directory));
        let guard = Some(guard);
        Ok(Self { power, guard })
    }

    /// For the desktop part of the installed host. Its helper process calls
    /// [`guard_managed`].
    pub fn managed(manager: Manager, guard: fn() -> io::Result<Command>) -> Self {
        let power = Power::Manager(manager);
        let guard = Some(guard);
        Self { power, guard }
    }

    /// For the part that is there while nobody is signed in. The manager switches the
    /// display off if that part dies, and Windows goes back to the other screens.
    pub fn without_guard(manager: Manager) -> Self {
        let power = Power::Manager(manager);
        Self { power, guard: None }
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

    /// Switches off a display that an earlier run left on. Returns whether there
    /// was one, or `None` if a running host has the lock.
    fn clean_up(&self) -> Result<Option<bool>, Error> {
        let was_on = match &self.power {
            Power::Own(place) => place.clean_up()?,
            // The manager did that before it started us.
            Power::Manager(_) => Some(false),
        };
        match was_on {
            Some(true) => screens_are_back()?,
            Some(false) => sound::restore_leftovers(false),
            None => {}
        }
        Ok(was_on)
    }

    /// The same, but later than at the start.
    fn clean_up_again(&self) -> Result<(), Error> {
        let screens = Layout::current()?.screens()?;
        if !screens.iter().any(Screen::is_virtual) {
            return Ok(());
        }
        match &self.power {
            Power::Own(_) => drop(self.clean_up()?),
            // An error if it is not ours.
            Power::Manager(manager) => {
                manager.ask(Question::Off)?;
                screens_are_back()?;
            }
        }
        Ok(())
    }
}

/// Runs in the helper process of the desktop part. Waits until that ends, and puts back
/// what it did not. The manager switches the display off. `was` as for [`LockWatch`].
pub fn guard_managed(lock: Lock, was: bool) -> Result<(), Error> {
    let lock = LockWatch::start(lock, was)?;
    if guard::host_was_lost()? {
        controls::release_everything();
        // It may be out of reach already, and the screens matter more.
        let _ = lock.finish();
        screens_are_back()?;
    }
    Ok(())
}

/// Waits until the ordinary screens are back, and puts the speakers back.
fn screens_are_back() -> Result<(), Error> {
    // Windows goes back to them by itself. Asking for them is only a second try.
    if wait_for("removed", || Ok(real_screens()?.is_some())).is_err() {
        layout::apply_remembered()?;
        wait_for("removed", || Ok(real_screens()?.is_some()))?;
    }
    sound::restore_leftovers(true);
    Ok(())
}

impl DisplayBackend for VirtualScreenBackend {
    type Display = VirtualScreen;
    type Error = Error;

    fn remove_leftovers(&self) -> Result<Vec<String>, Error> {
        let removed = self.clean_up()? == Some(true);
        Ok(removed.then(|| DRIVER_NAME.into()).into_iter().collect())
    }

    fn create(&self, mode: DisplayMode) -> Result<VirtualScreen, Error> {
        // The last session may not have managed to switch it off.
        self.clean_up_again()?;
        let before = Layout::current()?;
        let screens_before = before.screens()?;
        let guard = self.guard.map(|command| Guard::start(command()?));
        let mut guard = guard.transpose()?;
        let switch = match self.power.on(mode) {
            Ok(switch) => switch,
            Err(error) => {
                if let Some(guard) = &mut guard {
                    guard.dismiss();
                }
                return Err(error);
            }
        };
        // Every error below switches it off.
        let mut display = VirtualScreen {
            switch,
            before,
            screens_before,
            name: String::new(),
            mode,
            offered: settings::offered(mode),
            removed: false,
            guard,
        };
        wait_for("ready", || {
            let screens = Layout::current()?.screens()?;
            Ok(screens.iter().any(Screen::is_virtual))
        })?;
        display.change(mode)?;
        Ok(display)
    }
}

/// The virtual display, which is the only screen until this value is dropped.
pub struct VirtualScreen {
    // Released before the guard sees that we are gone, because the guard needs its lock.
    switch: Switch,
    before: Layout,
    screens_before: Vec<Screen>,
    name: String,
    mode: DisplayMode,
    /// The modes that it can change to while it is on.
    offered: Vec<DisplayMode>,
    removed: bool,
    guard: Option<Guard>,
}

impl VirtualScreen {
    /// The mode that it can have and that is most like this one.
    pub fn nearest(&self, wanted: DisplayMode) -> DisplayMode {
        settings::nearest(&self.offered, wanted).unwrap_or(self.mode)
    }

    /// Gives it another mode while it is in use, which has to be from [`Self::nearest`].
    /// After an error, it has its old mode again, if that is possible.
    pub fn resize(&mut self, mode: DisplayMode) -> Result<(), Error> {
        let old = self.mode;
        self.change(mode).inspect_err(|_| {
            let _ = self.change(old);
        })
    }

    /// Makes it the only screen, in this mode.
    fn change(&mut self, mode: DisplayMode) -> Result<(), Error> {
        let (only, name) = Layout::current()?.only_virtual(mode)?;
        self.name = name;
        match (only.apply(), &self.switch) {
            // A prompt or the lock screen has the screen.
            (Err(Error::Screens(_, code)), Switch::Manager(manager))
                if code == ERROR_ACCESS_DENIED.0 =>
            {
                manager.ask(Question::Only(mode))?;
            }
            (result, _) => result?,
        }
        wait_for("the only screen", || {
            let screens = Layout::current()?.screens()?;
            Ok(matches!(&screens[..], [s] if s.is_virtual() && s.has_mode(mode)))
        })?;
        self.mode = mode;
        Ok(())
    }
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
        self.switch.off()?;
        let restored = || Ok(Layout::current()?.screens()? == self.screens_before);
        if wait_for("removed", restored).is_err() {
            layout::apply_remembered()?;
            wait_for("replaced by the old screens", restored)?;
        }
        self.removed = true;
        // Here and not where the sound ends, because it may hang, and because speakers in a
        // monitor are only back now.
        sound::restore_leftovers(true);
        if let Some(guard) = &mut self.guard {
            guard.dismiss();
        }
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
        manager::beat();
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
