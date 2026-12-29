//! A helper process that removes the virtual display, locks the desktop again and puts the
//! choice of the speaker back when the host ends without doing so.
//!
//! The host holds one end of a pipe. The kernel closes it when the host ends in any way,
//! even a hard kill, and the helper then sees the end of its input. A host that ends
//! normally ends the helper first, unless there is still something to do.

use std::{
    fs::File,
    io::{self, BufRead},
    os::{fd::AsFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
};

use crate::sound;

/// Tells the helper to lock the desktop if the host ends now.
pub(crate) const LOCK_AGAIN: u8 = b'L';
/// Takes that back.
pub(crate) const DONE: u8 = b'-';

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

    /// The way to tell the helper something, for [`LockWatch`].
    ///
    /// [`LockWatch`]: crate::lock::LockWatch
    pub fn line(&self) -> io::Result<File> {
        let input = self.0.stdin.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
        Ok(input.as_fd().try_clone_to_owned()?.into())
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

/// Runs in the helper. Returns when the host is gone, and says whether to lock the desktop.
pub(crate) fn wait_for_host() -> bool {
    last_word(io::stdin().lock()) == Some(LOCK_AGAIN)
}

fn last_word(host: impl BufRead) -> Option<u8> {
    host.bytes().map_while(Result::ok).last()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_word_counts() {
        assert_eq!(last_word(&[][..]), None);
        assert_eq!(last_word(&[LOCK_AGAIN][..]), Some(LOCK_AGAIN));
        assert_eq!(last_word(&[LOCK_AGAIN, DONE][..]), Some(DONE));
    }
}
