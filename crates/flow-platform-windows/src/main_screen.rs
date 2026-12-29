//! Sessions on the main screen as it is, for a host that was not installed. No screen is
//! switched on or off, so only the speakers and held keys have to be put back.

use std::process::Command;

use crate::{Error, controls, guard, guard::Guard, sound};

/// Puts back what an earlier run has left.
pub fn clean_up() {
    sound::restore_leftovers(false);
}

/// A session, until it is dropped. A helper cleans up if this program ends before that.
pub struct Session(Guard);

impl Session {
    /// `guard` has to run [`guard`].
    pub fn start(guard: Command) -> Result<Self, Error> {
        Guard::start(guard).map(Self)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        sound::restore_leftovers(true);
        self.0.dismiss();
    }
}

/// Runs in the helper.
pub fn guard() -> Result<(), Error> {
    if guard::host_was_lost()? {
        controls::release_everything();
        sound::restore_leftovers(true);
    }
    Ok(())
}
