//! Shows the screen to one client at a time, the same on every platform. The network part
//! brings the clients.

use std::{
    error::Error,
    sync::mpsc::{Receiver, TryRecvError},
    time::Duration,
};

use flow_core::{
    link::Show,
    live::Now,
    show::End,
    tray::{Choice, Status},
};

use crate::{icon::Icon, network::Network, say};

pub struct Options {
    pub test_picture: bool,
    /// The test picture answers to a key.
    pub key_test: bool,
    /// Show an icon with a menu.
    pub icon: bool,
    /// Clients cannot use the mouse and keyboard, whatever the network part says.
    pub view_only: bool,
}

/// Serves clients until a stop is requested. `run` sets up a screen for one client,
/// streams it, and puts everything back.
pub fn serve(
    options: &Options,
    stopped: &Receiver<()>,
    now: Now,
    mut run: impl FnMut(&mut Show, &mut dyn FnMut() -> bool) -> Result<End, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let network = Network::start(now)?;
    let icon = options.icon.then(Icon::start).transpose();
    let icon = icon.unwrap_or_else(|e| {
        say(&format!("there is no icon: {e}"));
        None
    });
    let mut quit = false;
    while !quit {
        quit = !matches!(stopped.try_recv(), Err(TryRecvError::Empty));
        // Without a client, there is only one thing to choose.
        quit |= icon.as_ref().and_then(Icon::choice) == Some(Choice::Stop);
        let Some(mut show) = network.end().next(Duration::from_millis(50))? else {
            continue;
        };
        if let Some(icon) = &icon {
            icon.show(Status::connected(&show.name));
        }
        let mut leave = false;
        let mut stop = || {
            quit |= !matches!(stopped.try_recv(), Err(TryRecvError::Empty));
            match icon.as_ref().and_then(Icon::choice) {
                Some(Choice::Stop) => quit = true,
                Some(Choice::Disconnect) => leave = true,
                None => {}
            }
            quit || leave
        };
        let result = run(&mut show, &mut stop);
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
    Ok(())
}
