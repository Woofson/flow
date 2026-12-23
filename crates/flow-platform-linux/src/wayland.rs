//! Shared parts of our Wayland connections.

use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::Arc,
    time::Instant,
};

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use wayland_client::{Connection, EventQueue, backend::WaylandError};

use crate::{capture::Error, hyprland::Hyprland};

/// Connects to the Wayland socket of the Hyprland instance we control.
pub fn connect(hyprland: &Hyprland) -> Result<Connection, Error> {
    let stream = UnixStream::connect(hyprland.wayland_socket()?).map_err(Error::Io)?;
    Connection::from_socket(stream).map_err(|e| Error::Wayland(e.to_string()))
}

/// Tells a thread that waits for Wayland events to stop.
#[derive(Clone)]
pub struct Stop(Arc<OwnedFd>);

impl Stop {
    pub fn new() -> io::Result<Self> {
        let flags = EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK;
        Ok(Self(Arc::new(eventfd(0, flags)?)))
    }

    pub fn stop(&self) {
        // Can only fail when the counter is full, and then it is already set.
        let _ = rustix::io::write(&*self.0, &1u64.to_ne_bytes());
    }

    pub fn is_stopped(&self) -> bool {
        let mut fds = [PollFd::new(&*self.0, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default())).is_ok_and(|n| n > 0)
    }
}

/// Handles events until `done` returns true. Returns false if it was stopped or
/// the deadline passed first.
pub fn wait<S: 'static>(
    connection: &Connection,
    queue: &mut EventQueue<S>,
    state: &mut S,
    stop: &Stop,
    deadline: Option<Instant>,
    done: impl Fn(&S) -> bool,
) -> Result<bool, Error> {
    loop {
        queue.dispatch_pending(state).map_err(wayland)?;
        if done(state) {
            return Ok(true);
        }
        match connection.flush() {
            Ok(()) => {}
            // The socket is full for a moment; the next round tries again.
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(wayland(e)),
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let left = left.map(|d| Timespec {
            tv_sec: d.as_secs() as i64,
            tv_nsec: i64::from(d.subsec_nanos()),
        });
        let socket = guard.connection_fd();
        let mut fds = [
            PollFd::new(&socket, PollFlags::IN),
            PollFd::new(&*stop.0, PollFlags::IN),
        ];
        match poll(&mut fds, left.as_ref()) {
            Ok(0) => return Ok(false),
            Ok(_) if !fds[1].revents().is_empty() => return Ok(false),
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(Error::Io(e.into())),
        }
        match guard.read() {
            Ok(_) => {}
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(wayland(e)),
        }
    }
}

pub fn wayland(e: impl std::fmt::Display) -> Error {
    Error::Wayland(e.to_string())
}
