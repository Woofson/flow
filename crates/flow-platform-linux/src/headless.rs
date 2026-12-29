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
                removed: false,
                _lock: lock,
            };
            display.hyprland.create_headless(&display.name)?;
            wait_for("ready", || {
                let monitors = display.hyprland.monitors()?;
                Ok(monitors
                    .iter()
                    .any(|m| m.name == display.name && has_mode(m, mode)))
            })?;
            return Ok(display);
        }
        Err(Error::NoFreeName)
    }
}

/// A headless output that exists until this value is dropped.
pub struct HeadlessDisplay {
    hyprland: Hyprland,
    name: String,
    removed: bool,
    // Held until after the output is gone.
    _lock: File,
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
    }

    fn json(name: &str, x: i32, width: u32, height: u32) -> String {
        format!(
            r#"{{"name":"{name}","x":{x},"y":0,"width":{width},"height":{height},"refreshRate":120.0,"scale":1.0,"transform":0,"disabled":false}}"#
        )
    }

    impl Fake {
        fn answer(&mut self, request: &str) -> String {
            if request == "j/monitors all" {
                let width = if self.refuse_mode { 1280 } else { 1920 };
                let mut all = vec![json("DP-1", 0, 5120, 1440)];
                all.extend(self.outputs.iter().map(|n| json(n, 5120, width, 1080)));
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
                self.cursor = (numbers[0], numbers[1]);
            } else if !request.starts_with("/eval hl.monitor(") {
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
