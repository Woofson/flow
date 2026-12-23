//! Talks to Hyprland over its command socket, the one `hyprctl` uses.

use std::{
    env, fmt, fs,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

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
    /// Every display name is in use by a running program.
    NoFreeName,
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
            Self::NoFreeName => f.write_str("too many virtual displays are in use"),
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

    pub fn cursor(&self) -> Result<Point, Error> {
        self.query("cursorpos")
    }

    pub fn move_cursor(&self, to: Point) -> Result<(), Error> {
        let Point { x, y } = to;
        self.command(&format!(
            "eval hl.dispatch(hl.dsp.cursor.move({{ x = {x}, y = {y} }}))"
        ))
    }

    /// Sets the mode and position an output gets when it appears. `name` and
    /// `mode` must not contain quotes; callers only pass text they made themselves.
    pub(crate) fn set_monitor_rule(&self, name: &str, mode: &str, at: Point) -> Result<(), Error> {
        let Point { x, y } = at;
        self.command(&format!(
            "eval hl.monitor({{ output = \"{name}\", mode = \"{mode}\", position = \"{x}x{y}\", scale = 1 }})"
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
    fn rotation_and_scale_change_the_logical_size() {
        let mut m: Monitor = serde_json::from_str(MONITOR).unwrap();
        m.transform = 1;
        m.scale = 2.0;
        assert_eq!(m.logical_size(), (720, 2560));
    }
}
