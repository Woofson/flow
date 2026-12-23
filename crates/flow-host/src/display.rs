//! Creating and removing a virtual display, the same on every platform.

use std::{
    error::Error,
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use flow_core::display::{DisplayBackend, DisplayMode, VirtualDisplay};

use crate::{DisplayArgs, say};

/// Gets a message on Ctrl+C and other requests to stop. Call it before a display
/// exists, so that nothing can end the program without cleaning up.
pub fn stop_signal() -> Result<Receiver<()>, Box<dyn Error>> {
    let (stop, stopped) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = stop.send(());
    })?;
    Ok(stopped)
}

/// Creates a display and keeps it until the time is up or a stop is requested.
pub fn hold<B>(
    backend: &B,
    args: &DisplayArgs,
    stopped: &Receiver<()>,
) -> Result<(), Box<dyn Error>>
where
    B: DisplayBackend<Error: 'static>,
{
    let mut display = create(backend, args.mode)?;
    match args.seconds {
        Some(s) => {
            let _ = stopped.recv_timeout(Duration::from_secs(s));
        }
        None => stopped.recv()?,
    }
    remove(&mut display)
}

pub fn create<B>(backend: &B, mode: DisplayMode) -> Result<B::Display, Box<dyn Error>>
where
    B: DisplayBackend<Error: 'static>,
{
    for name in backend.remove_leftovers()? {
        say(&format!("removed {name}, left over from an earlier run"));
    }
    let display = backend.create(mode)?;
    say(&format!("created {} at {mode}", display.name()));
    Ok(display)
}

pub fn remove<D>(display: &mut D) -> Result<(), Box<dyn Error>>
where
    D: VirtualDisplay<Error: 'static>,
{
    display.remove()?;
    say(&format!("removed {}", display.name()));
    Ok(())
}
