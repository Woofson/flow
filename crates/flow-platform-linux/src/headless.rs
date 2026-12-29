//! Virtual displays as Hyprland headless outputs.
//!
//! Each display is named `FLOW-1` to `FLOW-16` and has a lock file. The kernel
//! releases the lock when the program ends in any way, so a `FLOW` output whose
//! lock is free was left behind and can be removed.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use flow_core::display::{DisplayBackend, DisplayMode, VirtualDisplay};

use crate::{
    guard,
    hyprland::{Error, Hyprland, Monitor, Point, runtime_dir},
    lock,
};

const PREFIX: &str = "FLOW-";
const MAX_DISPLAYS: u32 = 16;
const WAIT: Duration = Duration::from_secs(2);

/// Creates headless outputs in the running Hyprland.
pub struct HeadlessBackend {
    hyprland: Hyprland,
    lock_dir: PathBuf,
}

impl HeadlessBackend {
    pub fn from_env() -> Result<Self, Error> {
        Self::new(Hyprland::from_env()?, runtime_dir()?.join("remote-flow"))
    }

    fn new(hyprland: Hyprland, lock_dir: PathBuf) -> Result<Self, Error> {
        fs::create_dir_all(&lock_dir)?;
        Ok(Self { hyprland, lock_dir })
    }

    /// Runs in the helper process of [`guard::Guard`]: waits until the host that started
    /// it is gone, removes what it left behind, and locks the desktop if that is still due.
    pub fn guard(&self) -> Result<(), Error> {
        let lock_again = guard::wait_for_host();
        // The kernel can take a moment to release the lock.
        let start = Instant::now();
        let removed = loop {
            let result = self.remove_leftovers();
            if start.elapsed() > WAIT {
                break result;
            }
            thread::sleep(Duration::from_millis(50));
        };
        lock::settle(&self.hyprland, lock_again)?;
        removed.map(|_| ())
    }

    /// Takes the lock for a name, or returns `None` if a running program has it.
    /// Lock files are never deleted: that would let two programs lock one name.
    fn lock(&self, name: &str) -> Result<Option<File>, Error> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.lock_dir.join(format!("{name}.lock")))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }
}

impl DisplayBackend for HeadlessBackend {
    type Display = HeadlessDisplay;
    type Error = Error;

    fn remove_leftovers(&self) -> Result<Vec<String>, Error> {
        let mut removed = Vec::new();
        for monitor in self.hyprland.monitors()? {
            if !is_our_name(&monitor.name) {
                continue;
            }
            if let Some(_lock) = self.lock(&monitor.name)? {
                remove_output(&self.hyprland, &monitor.name)?;
                removed.push(monitor.name);
            }
        }
        Ok(removed)
    }

    fn create(&self, mode: DisplayMode) -> Result<HeadlessDisplay, Error> {
        for number in 1..=MAX_DISPLAYS {
            let name = format!("{PREFIX}{number}");
            let Some(lock) = self.lock(&name)? else {
                continue;
            };
            remove_output(&self.hyprland, &name)?;
            let at = free_position(&self.hyprland.monitors()?);
            self.hyprland
                .set_monitor_rule(&name, &mode.to_string(), at)?;
            // Built before the output exists, so every error below removes it.
            let display = HeadlessDisplay {
                hyprland: self.hyprland.clone(),
                name,
                mode,
                removed: false,
                _lock: lock,
            };
            display.hyprland.create_headless(&display.name)?;
            display.wait_until_it_has(mode)?;
            return Ok(display);
        }
        Err(Error::NoFreeName)
    }
}

/// A headless output that exists until this value is dropped.
pub struct HeadlessDisplay {
    hyprland: Hyprland,
    name: String,
    mode: DisplayMode,
    removed: bool,
    // Held until after the output is gone.
    _lock: File,
}

impl HeadlessDisplay {
    /// Gives the display another size while it is in use. After an error, it has its old
    /// size again, if that is possible.
    pub fn resize(&mut self, mode: DisplayMode) -> Result<(), Error> {
        let pointer = self.pointer_on_it()?;
        let result = self.change(mode);
        if result.is_ok() {
            self.mode = mode;
        } else {
            let _ = self.change(self.mode);
        }
        if let Some(place) = pointer {
            // The display has its size anyway, and the next movement of the client's mouse
            // brings the pointer back too.
            let _ = self.keep_pointer(place);
        }
        result
    }

    fn change(&self, mode: DisplayMode) -> Result<(), Error> {
        // A larger one must not cover a screen to its right.
        let mut others = self.hyprland.monitors()?;
        others.retain(|m| m.name != self.name);
        let at = free_position(&others);
        self.hyprland
            .set_monitor_rule(&self.name, &mode.to_string(), at)?;
        self.wait_until_it_has(mode)
    }

    fn wait_until_it_has(&self, mode: DisplayMode) -> Result<(), Error> {
        wait_for("ready", || {
            let monitors = self.hyprland.monitors()?;
            Ok(monitors
                .iter()
                .any(|m| m.name == self.name && has_mode(m, mode)))
        })
    }

    fn monitor(&self) -> Result<Option<Monitor>, Error> {
        let monitors = self.hyprland.monitors()?;
        Ok(monitors.into_iter().find(|m| m.name == self.name))
    }

    /// Where the pointer is on this display, as parts of its width and height.
    fn pointer_on_it(&self) -> Result<Option<(f64, f64)>, Error> {
        let pointer = self.hyprland.cursor()?;
        Ok(self.monitor()?.filter(|m| m.contains(pointer)).map(|m| {
            let (width, height) = m.logical_size();
            let part = |v: i32, len: i32| f64::from(v) / f64::from(len);
            (part(pointer.x - m.x, width), part(pointer.y - m.y, height))
        }))
    }

    /// A pointer that is left outside would bring the keys of the client to a window on
    /// another screen.
    fn keep_pointer(&self, (x, y): (f64, f64)) -> Result<(), Error> {
        let Some(monitor) = self.monitor()? else {
            return Ok(());
        };
        if monitor.contains(self.hyprland.cursor()?) {
            return Ok(());
        }
        let (width, height) = monitor.logical_size();
        let place = |part: f64, len: i32| (part * f64::from(len)) as i32;
        self.hyprland.move_cursor(Point {
            x: monitor.x + place(x, width),
            y: monitor.y + place(y, height),
        })
    }
}

impl VirtualDisplay for HeadlessDisplay {
    type Error = Error;

    fn name(&self) -> &str {
        &self.name
    }

    fn remove(&mut self) -> Result<(), Error> {
        if !self.removed {
            remove_output(&self.hyprland, &self.name)?;
            self.removed = true;
        }
        Ok(())
    }
}

impl Drop for HeadlessDisplay {
    fn drop(&mut self) {
        // Nothing can be reported from here. A display that stays is removed by
        // the next start. Callers that want the error call `remove` first.
        let _ = self.remove();
    }
}

/// Removes an output if it exists and puts the pointer back. Hyprland moves the
/// pointer to the middle of a monitor whenever an output goes away.
fn remove_output(hyprland: &Hyprland, name: &str) -> Result<(), Error> {
    let monitors = hyprland.monitors()?;
    let Some(output) = monitors.iter().find(|m| m.name == name) else {
        return Ok(());
    };
    // A pointer on the output itself has no old place to return to.
    let pointer = hyprland.cursor().ok().filter(|p| !output.contains(*p));
    hyprland.remove_output(name)?;
    wait_for("removed", || {
        Ok(hyprland.monitors()?.iter().all(|m| m.name != name))
    })?;
    if let Some(before) = pointer
        && hyprland.cursor().is_ok_and(|now| now != before)
    {
        // The display is gone, which is what matters; a pointer in the wrong
        // place is not worth failing for.
        let _ = hyprland.move_cursor(before);
    }
    Ok(())
}

fn wait_for(what: &'static str, done: impl Fn() -> Result<bool, Error>) -> Result<(), Error> {
    let start = Instant::now();
    while !done()? {
        if start.elapsed() > WAIT {
            return Err(Error::DisplayTimeout(what));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn is_our_name(name: &str) -> bool {
    (1..=MAX_DISPLAYS).any(|n| name == format!("{PREFIX}{n}"))
}

fn has_mode(m: &Monitor, mode: DisplayMode) -> bool {
    !m.disabled
        && (m.width, m.height) == (mode.width(), mode.height())
        && (m.refresh_rate - f64::from(mode.refresh_hz())).abs() < 1.0
}

/// A place to the right of every monitor, so nothing overlaps or moves.
fn free_position(monitors: &[Monitor]) -> Point {
    let right = |m: &Monitor| m.x.saturating_add(m.logical_size().0);
    let x = monitors.iter().filter(|m| !m.disabled).map(right).max();
    Point {
        x: x.unwrap_or(0),
        y: 0,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
    };

    use super::*;

    /// Just enough of Hyprland to test the logic without a desktop.
    #[derive(Default)]
    struct Fake {
        outputs: Vec<String>,
        cursor: (i32, i32),
        refuse_mode: bool,
        refuse_pointer: bool,
        /// Of our output, once it was set.
        size: Option<(u32, u32)>,
    }

    fn json(name: &str, x: i32, width: u32, height: u32) -> String {
        format!(
            r#"{{"name":"{name}","x":{x},"y":0,"width":{width},"height":{height},"refreshRate":120.0,"scale":1.0,"transform":0,"disabled":false}}"#
        )
    }

    impl Fake {
        fn answer(&mut self, request: &str) -> String {
            if request == "j/monitors all" {
                let (width, height) = self.size.unwrap_or((1920, 1080));
                let width = if self.refuse_mode { 1280 } else { width };
                let mut all = vec![json("DP-1", 0, 5120, 1440)];
                all.extend(self.outputs.iter().map(|n| json(n, 5120, width, height)));
                return format!("[{}]", all.join(","));
            }
            if request == "j/cursorpos" {
                return format!(r#"{{"x":{},"y":{}}}"#, self.cursor.0, self.cursor.1);
            }
            if let Some(name) = request.strip_prefix("/output create headless ") {
                self.outputs.push(name.into());
            } else if let Some(name) = request.strip_prefix("/output remove ") {
                self.outputs.retain(|n| n != name);
                self.cursor = (2560, 720);
            } else if let Some(rest) = request.strip_prefix("/eval hl.dispatch(") {
                let numbers: Vec<i32> = rest
                    .split(|c: char| !c.is_ascii_digit())
                    .filter_map(|t| t.parse().ok())
                    .collect();
                if self.refuse_pointer {
                    return "no".into();
                }
                self.cursor = (numbers[0], numbers[1]);
            } else if let Some(rest) = request.strip_prefix("/eval hl.monitor(") {
                let mode = rest.split('"').nth(3).unwrap();
                let mode: DisplayMode = mode.parse().unwrap();
                if mode.width() != 666 {
                    self.size = Some((mode.width(), mode.height()));
                }
            } else {
                return "unknown request".into();
            }
            "ok".into()
        }
    }

    fn start(test: &str, fake: Fake) -> (HeadlessBackend, Arc<Mutex<Fake>>) {
        let dir = std::env::temp_dir().join(format!("flow-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("sock")).unwrap();
        let shared = Arc::new(Mutex::new(fake));
        let state = shared.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut buffer = [0; 1024];
                let n = stream.read(&mut buffer).unwrap();
                let request = std::str::from_utf8(&buffer[..n]).unwrap();
                let reply = state.lock().unwrap().answer(request);
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        let backend = HeadlessBackend::new(Hyprland::at(&dir.join("sock")), dir.join("locks"));
        (backend.unwrap(), shared)
    }

    fn mode() -> DisplayMode {
        "1920x1080@120".parse().unwrap()
    }

    #[test]
    fn drop_removes_the_display_and_restores_the_pointer() {
        let (backend, fake) = start(
            "drop",
            Fake {
                cursor: (10, 20),
                ..Fake::default()
            },
        );
        let display = backend.create(mode()).unwrap();
        assert_eq!(display.name(), "FLOW-1");
        assert_eq!(fake.lock().unwrap().outputs, ["FLOW-1"]);
        drop(display);
        assert!(fake.lock().unwrap().outputs.is_empty());
        assert_eq!(fake.lock().unwrap().cursor, (10, 20));
    }

    #[test]
    fn a_pointer_stays_on_a_display_that_becomes_smaller() {
        let (backend, fake) = start("smaller", Fake::default());
        let mut display = backend.create(mode()).unwrap();
        let resize = |display: &mut HeadlessDisplay, mode: &str, cursor| {
            fake.lock().unwrap().cursor = cursor;
            display.resize(mode.parse().unwrap()).unwrap();
            fake.lock().unwrap().cursor
        };
        // On it and still on it, on it and then outside, and somewhere else.
        let (inside, outside) = ((5130, 20), (5120 + 1440, 810));
        assert_eq!(resize(&mut display, "1280x720@120", inside), inside);
        assert_eq!(resize(&mut display, "1920x1080@120", inside), inside);
        assert_eq!(
            resize(&mut display, "1280x720@120", outside),
            (5120 + 960, 540)
        );
        assert_eq!(resize(&mut display, "800x600@120", (10, 20)), (10, 20));
    }

    #[test]
    fn a_pointer_that_stays_outside_does_not_undo_the_change() {
        let (backend, fake) = start("outside", Fake::default());
        let mut display = backend.create(mode()).unwrap();
        fake.lock().unwrap().refuse_pointer = true;
        fake.lock().unwrap().cursor = (5120 + 1440, 810);
        display.resize("1280x720@120".parse().unwrap()).unwrap();
        assert_eq!(fake.lock().unwrap().size, Some((1280, 720)));
    }

    #[test]
    fn a_display_that_cannot_change_keeps_its_size() {
        let (backend, fake) = start("keep", Fake::default());
        let mut display = backend.create(mode()).unwrap();
        let refused = display.resize("666x600@120".parse().unwrap());
        assert!(matches!(refused, Err(Error::DisplayTimeout("ready"))));
        assert_eq!(fake.lock().unwrap().size, Some((1920, 1080)));
        display.resize("1280x720@120".parse().unwrap()).unwrap();
        assert_eq!(fake.lock().unwrap().size, Some((1280, 720)));
    }

    #[test]
    fn a_panic_removes_the_display() {
        let (backend, fake) = start("panic", Fake::default());
        let result = thread::spawn(move || {
            let _display = backend.create(mode()).unwrap();
            panic!("on purpose");
        })
        .join();
        assert!(result.is_err());
        assert!(fake.lock().unwrap().outputs.is_empty());
    }

    #[test]
    fn a_display_with_the_wrong_mode_is_removed_again() {
        let (backend, fake) = start(
            "mode",
            Fake {
                refuse_mode: true,
                ..Fake::default()
            },
        );
        assert!(matches!(
            backend.create(mode()),
            Err(Error::DisplayTimeout("ready"))
        ));
        assert!(fake.lock().unwrap().outputs.is_empty());
    }

    #[test]
    fn only_abandoned_displays_are_leftovers() {
        let outputs = ["FLOW-2", "FLOW-99", "HEADLESS-1"]
            .map(String::from)
            .to_vec();
        let (backend, fake) = start(
            "leftover",
            Fake {
                outputs,
                ..Fake::default()
            },
        );
        let running = backend.create(mode()).unwrap();
        assert_eq!(running.name(), "FLOW-1");
        assert_eq!(backend.remove_leftovers().unwrap(), ["FLOW-2"]);
        assert_eq!(
            fake.lock().unwrap().outputs,
            ["FLOW-99", "HEADLESS-1", "FLOW-1"]
        );
        let second = backend.create(mode()).unwrap();
        assert_eq!(second.name(), "FLOW-2");
    }

    #[test]
    fn new_displays_go_to_the_right() {
        let monitors: Vec<Monitor> = [json("A", -1920, 1920, 1080), json("B", 0, 2560, 1440)]
            .iter()
            .map(|t| serde_json::from_str(t).unwrap())
            .collect();
        assert_eq!(free_position(&monitors), Point { x: 2560, y: 0 });
        assert_eq!(free_position(&[]), Point { x: 0, y: 0 });
    }
}
