//! Talks to Hyprland over its command socket, the one `hyprctl` uses.

use std::{
    env, fmt, fs,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use flow_core::place::Place;
use serde::{Deserialize, de::DeserializeOwned};

/// Longest reply that is accepted.
const MAX_REPLY: u64 = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub enum Error {
    /// No running Hyprland was found, or more than one.
    NoInstance(String),
    Io(io::Error),
    ReplyTooLong,
    /// Hyprland's reply was not the JSON we expected.
    BadReply(serde_json::Error),
    /// Hyprland answered with an error.
    Refused {
        command: String,
        reply: String,
    },
    /// The display did not reach the wanted state in time.
    DisplayTimeout(&'static str),
    /// Hyprland shows no window of that program.
    NoWindow,
    /// Every display name is in use by a running program.
    NoFreeName,
    /// The lock screen does not start, or does not lock the desktop.
    NotLocked,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoInstance(why) => write!(f, "cannot find Hyprland: {why}"),
            Self::Io(e) => write!(f, "cannot talk to Hyprland: {e}"),
            Self::ReplyTooLong => f.write_str("Hyprland's reply is too long"),
            Self::BadReply(e) => write!(f, "cannot read Hyprland's reply: {e}"),
            Self::Refused { command, reply } => {
                write!(f, "Hyprland refused `{command}`: {reply}")
            }
            Self::DisplayTimeout(what) => write!(f, "the virtual display was not {what} in time"),
            Self::NoWindow => f.write_str("Hyprland does not know the window"),
            Self::NoFreeName => f.write_str("too many virtual displays are in use"),
            Self::NotLocked => f.write_str("hyprlock does not lock the desktop"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// An output as Hyprland lists it.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_rate: f64,
    pub scale: f64,
    pub transform: u32,
    pub disabled: bool,
}

impl Monitor {
    /// Width and height on the desktop, after rotation and scaling.
    pub fn logical_size(&self) -> (i32, i32) {
        // Odd transforms are the ones rotated by 90 or 270 degrees.
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let scaled = |v: u32| (f64::from(v) / scale).ceil() as i32;
        (scaled(w), scaled(h))
    }

    pub fn contains(&self, p: Point) -> bool {
        let (w, h) = self.logical_size();
        let inside = |v: i32, start: i32, len: i32| v >= start && v < start.saturating_add(len);
        inside(p.x, self.x, w) && inside(p.y, self.y, h)
    }
}

/// A window as Hyprland lists it.
#[derive(Deserialize)]
struct OpenWindow {
    pid: i64,
    /// The number of its monitor.
    monitor: i64,
    at: [i32; 2],
    size: [i32; 2],
}

/// A monitor with what bars and the like keep free for themselves.
#[derive(Deserialize)]
struct Room {
    id: i64,
    /// At the left, top, right and bottom.
    reserved: [i32; 4],
    #[serde(flatten)]
    monitor: Monitor,
}

impl OpenWindow {
    fn place_for(&self, picture: (u32, u32), room: &Room) -> Place {
        let (width, height) = room.monitor.logical_size();
        let [left, top, right, bottom] = room.reserved;
        let free = Place {
            x: room.monitor.x.saturating_add(left),
            y: room.monitor.y.saturating_add(top),
            width: width.saturating_sub(left.saturating_add(right)),
            height: height.saturating_sub(top.saturating_add(bottom)),
        };
        let now = Place {
            x: self.at[0],
            y: self.at[1],
            width: self.size[0],
            height: self.size[1],
        };
        let scale = room.monitor.scale;
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let logical = |v: u32| (f64::from(v) / scale).round() as u32;
        now.around((logical(picture.0), logical(picture.1)), (0, 0), free)
    }
}

/// A position on the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// A connection to one running Hyprland.
#[derive(Clone, Debug)]
pub struct Hyprland {
    socket: PathBuf,
}

impl Hyprland {
    /// Finds Hyprland from the environment. Without `HYPRLAND_INSTANCE_SIGNATURE`,
    /// as in a user service, it takes the only running instance.
    pub fn from_env() -> Result<Self, Error> {
        let dir = runtime_dir()?.join("hypr");
        if let Some(signature) = env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
            return Ok(Self::at(&dir.join(signature).join(".socket.sock")));
        }
        let mut live = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| Error::NoInstance(e.to_string()))? {
            let socket = entry?.path().join(".socket.sock");
            // Old instances leave their folders behind, but nothing answers there.
            let candidate = Self::at(&socket);
            if candidate.cursor().is_ok() {
                live.push(candidate);
            }
        }
        match live.len() {
            1 => Ok(live.remove(0)),
            n => Err(Error::NoInstance(format!("{n} running instances"))),
        }
    }

    pub fn at(socket: &Path) -> Self {
        Self {
            socket: socket.to_owned(),
        }
    }

    /// The Wayland socket of this instance, from the file Hyprland writes for
    /// `hyprctl instances`: its process ID, then the socket name.
    pub(crate) fn wayland_socket(&self) -> Result<PathBuf, Error> {
        let lock = self.socket.with_file_name("hyprland.lock");
        let text = fs::read_to_string(lock)?;
        let name = text.lines().nth(1).unwrap_or_default().trim();
        if name.is_empty() || name.contains('/') {
            return Err(Error::NoInstance("no Wayland socket name".into()));
        }
        Ok(runtime_dir()?.join(name))
    }

    /// Sends one request and returns the raw reply.
    pub fn request(&self, request: &str) -> Result<String, Error> {
        let mut stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.write_all(request.as_bytes())?;
        let mut reply = Vec::new();
        stream.take(MAX_REPLY + 1).read_to_end(&mut reply)?;
        if reply.len() as u64 > MAX_REPLY {
            return Err(Error::ReplyTooLong);
        }
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    fn query<T: DeserializeOwned>(&self, what: &str) -> Result<T, Error> {
        serde_json::from_str(&self.request(&format!("j/{what}"))?).map_err(Error::BadReply)
    }

    fn command(&self, command: &str) -> Result<(), Error> {
        let reply = self.request(&format!("/{command}"))?;
        if reply.trim() == "ok" {
            return Ok(());
        }
        Err(Error::Refused {
            command: command.to_owned(),
            reply: reply.trim().chars().take(300).collect(),
        })
    }

    pub fn monitors(&self) -> Result<Vec<Monitor>, Error> {
        self.query("monitors all")
    }

    /// Whether the desktop is locked, and not just about to be.
    pub fn is_locked(&self) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Answer {
            locked: bool,
        }
        self.query("locked").map(|a: Answer| a.locked)
    }

    /// Whether a program with this environment, as in `/proc`, belongs to this instance.
    pub(crate) fn is_named_in(&self, environment: &[u8]) -> bool {
        let Some(signature) = self.socket.parent().and_then(Path::file_name) else {
            return false;
        };
        environment
            .split(|b| *b == 0)
            .filter_map(|v| v.strip_prefix(b"HYPRLAND_INSTANCE_SIGNATURE="))
            .any(|v| v == signature.as_encoded_bytes())
    }

    /// Starts a program that does not depend on this one. `name` must not contain quotes.
    pub(crate) fn start_program(&self, name: &str) -> Result<(), Error> {
        self.command(&format!("eval hl.exec_cmd(\"{name}\")"))
    }

    pub fn cursor(&self) -> Result<Point, Error> {
        self.query("cursorpos")
    }

    pub fn move_cursor(&self, to: Point) -> Result<(), Error> {
        let Point { x, y } = to;
        self.command(&format!(
            "eval hl.dispatch(hl.dsp.cursor.move({{ x = {x}, y = {y} }}))"
        ))
    }

    /// Gives the only window of a program the size of a picture, as far as there is room. It
    /// leaves full screen and floats from then on, because others have the size that the
    /// desktop gives them.
    pub fn fit_window(&self, pid: u32, picture: (u32, u32)) -> Result<(), Error> {
        let windows: Vec<OpenWindow> = self.query("clients")?;
        let window = windows.iter().find(|w| w.pid == i64::from(pid));
        let window = window.ok_or(Error::NoWindow)?;
        let monitors: Vec<Room> = self.query("monitors all")?;
        let room = monitors.iter().find(|m| m.id == window.monitor);
        let Place {
            x,
            y,
            width,
            height,
        } = window.place_for(picture, room.ok_or(Error::NoWindow)?);
        let it = format!("window = \"pid:{pid}\"");
        // All at once, so that the window does not get other sizes in between.
        self.command(&format!(
            "eval hl.dispatch(hl.dsp.window.fullscreen_state({{ internal = 0, client = 0, {it} }})) \
             hl.dispatch(hl.dsp.window.float({{ action = \"enable\", {it} }})) \
             hl.dispatch(hl.dsp.window.resize({{ x = {width}, y = {height}, {it} }})) \
             hl.dispatch(hl.dsp.window.move({{ x = {x}, y = {y}, {it} }}))"
        ))
    }

    /// Sets the mode and position an output gets when it appears. `name` and
    /// `mode` must not contain quotes; callers only pass text they made themselves.
    /// The place is up to Hyprland, which puts the newest monitor to the right of all others.
    /// With a fixed place, monitors without one would have to move out of its way.
    pub(crate) fn set_monitor_rule(&self, name: &str, mode: &str) -> Result<(), Error> {
        self.command(&format!(
            "eval hl.monitor({{ output = \"{name}\", mode = \"{mode}\", position = \"auto\", scale = 1 }})"
        ))
    }

    pub(crate) fn create_headless(&self, name: &str) -> Result<(), Error> {
        self.command(&format!("output create headless {name}"))
    }

    pub(crate) fn remove_output(&self, name: &str) -> Result<(), Error> {
        self.command(&format!("output remove {name}"))
    }
}

pub(crate) fn runtime_dir() -> Result<PathBuf, Error> {
    env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::NoInstance("XDG_RUNTIME_DIR is not set".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: &str = r#"{"name":"DP-1","x":-100,"y":0,"width":5120,"height":1440,
        "refreshRate":119.97,"scale":1,"transform":0,"disabled":false,"unknown":[1]}"#;

    #[test]
    fn reads_a_monitor() {
        let m: Monitor = serde_json::from_str(MONITOR).unwrap();
        assert_eq!(m.logical_size(), (5120, 1440));
        assert!(m.contains(Point { x: -100, y: 0 }));
        assert!(m.contains(Point { x: 5019, y: 1439 }));
        assert!(!m.contains(Point { x: 5020, y: 0 }));
    }

    #[test]
    fn a_window_for_a_picture_leaves_the_bars_free() {
        let text = MONITOR.replacen('{', r#"{"id":1,"reserved":[0,0,0,24],"#, 1);
        let mut room: Room = serde_json::from_str(&text).unwrap();
        let window = r#"{"pid":7,"monitor":1,"at":[-79,21],"size":[2518,1374],"x":[]}"#;
        let window: OpenWindow = serde_json::from_str(window).unwrap();
        let place = |x, y, width, height| Place {
            x,
            y,
            width,
            height,
        };
        let new = window.place_for((1920, 1080), &room);
        assert_eq!(new, place(220, 168, 1920, 1080));
        let new = window.place_for((5120, 1440), &room);
        assert_eq!(new, place(-100, 0, 5035, 1416));
        room.monitor.scale = 2.0;
        let new = window.place_for((1920, 1080), &room);
        assert_eq!((new.width, new.height), (960, 540));
    }

    #[test]
    fn programs_of_other_desktops_are_not_ours() {
        let hyprland = Hyprland::at(Path::new("/run/user/1/hypr/abc_1/.socket.sock"));
        assert!(hyprland.is_named_in(b"A=b\0HYPRLAND_INSTANCE_SIGNATURE=abc_1\0C=d\0"));
        assert!(!hyprland.is_named_in(b"HYPRLAND_INSTANCE_SIGNATURE=abc_12\0"));
        assert!(!hyprland.is_named_in(b"X=abc_1\0"));
        assert!(!hyprland.is_named_in(b""));
    }

    #[test]
    fn rotation_and_scale_change_the_logical_size() {
        let mut m: Monitor = serde_json::from_str(MONITOR).unwrap();
        m.transform = 1;
        m.scale = 2.0;
        assert_eq!(m.logical_size(), (720, 2560));
    }
}
