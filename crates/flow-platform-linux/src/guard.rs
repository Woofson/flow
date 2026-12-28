//! A helper process that removes the virtual display and puts the choice of the speaker
//! back when the host ends without doing so.
//!
//! The host holds one end of a pipe. The kernel closes it when the host ends in any way,
//! even a hard kill, and the helper then sees the end of its input. A host that ends
//! normally ends the helper first, unless there is still something to do.

use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
};

use crate::sound;

pub struct Guard(Child);

impl Guard {
    /// Starts the helper. `command` must call [`HeadlessBackend::guard`].
    ///
    /// [`HeadlessBackend::guard`]: crate::headless::HeadlessBackend::guard
    pub fn start(mut command: Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Its own group, so that Ctrl+C in a terminal does not end it too.
            .process_group(0)
            .spawn()
            .map(Self)
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // The thread with the sound may hang. The helper goes on once we are gone.
        if sound::has_leftovers() {
            return;
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs in the helper. Returns when the host is gone.
pub(crate) fn wait_for_host() {
    let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
}
