//! Shows the screen to one client at a time, the same on every platform. The network part
//! brings the clients.

use std::{
    error::Error,
    sync::mpsc::{Receiver, TryRecvError},
    time::Duration,
};

use flow_core::{
    link::{ScreenEnd, Show},
    show::End,
    tray::{Choice, Status},
};

use crate::{icon::Icon, say};

pub struct Options {
    pub test_picture: bool,
    /// The test picture answers to a key.
    pub key_test: bool,
    /// Show an icon with a menu.
    pub icon: bool,
    /// Where the icon finds the keys, instead of the usual place.
    pub settings: Option<std::path::PathBuf>,
    /// Where the network part listens, for the icon.
    pub listen: std::net::SocketAddr,
    /// Clients cannot use the mouse and keyboard, whatever the network part says.
    pub view_only: bool,
    /// Called again and again, for somebody who wants to know that this still works.
    pub beat: fn(),
    /// Whether another program is about to take over the client, which should not hear
    /// that this one ends.
    pub hands_over: fn() -> bool,
}

/// Each size is shown for this long, even if the client asks for others all the time.
pub const SHOWN: Duration = Duration::from_millis(300);

/// Serves clients until a stop is requested. `run` sets up a screen for one client,
/// streams it, and puts everything back. Returns whether the user has stopped the host with
/// the icon.
pub fn serve(
    options: &Options,
    network: &ScreenEnd,
    stopped: &Receiver<()>,
    mut run: impl FnMut(&mut Show, &mut dyn FnMut() -> bool) -> Result<End, Box<dyn Error>>,
) -> Result<bool, Box<dyn Error>> {
    let icon = options
        .icon
        .then(|| Icon::start(options.settings.as_deref(), options.listen))
        .transpose();
    let icon = icon.unwrap_or_else(|e| {
        say(&format!("there is no icon: {e}"));
        None
    });
    let mut quit = false;
    let mut chosen = false;
    while !quit {
        (options.beat)();
        // Without a client, there is only one thing to choose.
        chosen = icon.as_ref().and_then(Icon::choice) == Some(Choice::Stop);
        quit = chosen || !matches!(stopped.try_recv(), Err(TryRecvError::Empty));
        let Some(mut show) = network.next(Duration::from_millis(50))? else {
            continue;
        };
        if let Some(icon) = &icon {
            icon.show(Status::connected(&show.name));
        }
        let mut leave = false;
        let mut stop = || {
            (options.beat)();
            quit |= !matches!(stopped.try_recv(), Err(TryRecvError::Empty));
            match icon.as_ref().and_then(Icon::choice) {
                Some(Choice::Stop) => (quit, chosen) = (true, true),
                Some(Choice::Disconnect) => leave = true,
                Some(Choice::Pair | Choice::Clients | Choice::About) | None => {}
            }
            quit || leave
        };
        let result = run(&mut show, &mut stop);
        if (options.hands_over)() {
            if let Err(error) = result {
                say(&format!("error at the end: {error}"));
            }
            return Ok(false);
        }
        show.end(&match result {
            Ok(End::Gone(reason)) => reason,
            Ok(End::Stopped) if quit => "the host stopped".into(),
            Ok(End::Stopped) => "somebody at the host ended the session".into(),
            Err(error) => {
                say(&format!("error: {error}"));
                format!("the host could not go on: {error}")
            }
        });
        if let Some(icon) = &icon {
            icon.show(Status::Waiting);
        }
    }
    Ok(chosen)
}
