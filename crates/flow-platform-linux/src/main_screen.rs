//! Marks the virtual screen as the main one for X11 programs, which are most Windows games
//! too. Games offer the sizes of the main screen, and Hyprland marks none.

use std::{
    error::Error,
    io,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use x11rb::{
    connection::Connection,
    protocol::{
        randr::{ConnectionExt, Output},
        xproto::Window,
    },
};

/// Xwayland hears of a new screen a moment after Hyprland has made it.
const WAIT: Duration = Duration::from_secs(2);
const AGAIN: Duration = Duration::from_millis(50);
/// Ending must not hang if Xwayland does.
const END: Duration = Duration::from_millis(500);

type Failure = Box<dyn Error + Send + Sync>;

/// The screen stays the main one until this is dropped.
pub struct MainScreen {
    /// Dropping it is the sign to end.
    stop: Option<Sender<()>>,
    done: Receiver<()>,
}

impl MainScreen {
    /// Works in the background, so that the picture does not wait for it. `failed` hears
    /// what went wrong; everything else works without this.
    pub fn mark(output: &str, failed: impl FnOnce(Failure) + Send + 'static) -> io::Result<Self> {
        let (stop, stopped) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let output = output.to_owned();
        thread::Builder::new()
            .name("main screen".into())
            .spawn(move || {
                if let Err(e) = hold(&output, &stopped) {
                    failed(e);
                }
                let _ = finished.send(());
            })?;
        Ok(Self {
            stop: Some(stop),
            done,
        })
    }
}

impl Drop for MainScreen {
    fn drop(&mut self) {
        self.stop = None;
        let _ = self.done.recv_timeout(END);
    }
}

/// Marks the screen, waits for the end, and marks the one from before again.
fn hold(name: &str, stopped: &Receiver<()>) -> Result<(), Failure> {
    // From DISPLAY. A display without our screen belongs to another desktop.
    let (x, screen) = x11rb::connect(None)?;
    let root = x.setup().roots[screen].root;
    let start = Instant::now();
    let ours = loop {
        if let Some(output) = find(&x, root, name)? {
            break output;
        }
        if start.elapsed() > WAIT {
            return Err(format!("X11 has no screen {name}").into());
        }
        if stopped.recv_timeout(AGAIN) != Err(RecvTimeoutError::Timeout) {
            return Ok(());
        }
    };
    let before = x.randr_get_output_primary(root)?.reply()?.output;
    x.randr_set_output_primary(root, ours)?.check()?;
    let _ = stopped.recv();
    // Unless somebody has chosen another one since.
    if x.randr_get_output_primary(root)?.reply()?.output == ours {
        x.randr_set_output_primary(root, before)?.check()?;
    }
    Ok(())
}

fn find(x: &impl Connection, root: Window, name: &str) -> Result<Option<Output>, Failure> {
    let all = x.randr_get_screen_resources_current(root)?.reply()?;
    for output in all.outputs {
        let about = x.randr_get_output_info(output, all.config_timestamp)?;
        if about.reply()?.name == name.as_bytes() {
            return Ok(Some(output));
        }
    }
    Ok(None)
}
