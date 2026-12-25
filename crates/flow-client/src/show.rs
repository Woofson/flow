//! The thread that decodes frames and shows the newest one.

use std::{
    error::Error,
    sync::{
        Arc,
        atomic::AtomicU64,
        mpsc::{Receiver, RecvTimeoutError},
    },
    time::Duration,
};

use flow_core::stats::Times;
use flow_decode::{Method, Picture, Player};
use flow_platform_linux::now;
use tokio::sync::{Notify, oneshot};
use winit::window::Window;

use crate::{board::Board, say};

/// How often to look whether the window has a new size while no video comes.
const LOOK: Duration = Duration::from_millis(50);

/// A frame as it came from the network.
pub struct Arrived {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub at: Duration,
    /// From being shown on the host until `at`.
    pub delay: Option<Duration>,
}

/// The size of the window, width and height in one number so that they always match.
pub struct Size(pub AtomicU64);

#[derive(Default)]
struct Report {
    frames: u64,
    shown: u64,
    replaced: u64,
    hidden: u64,
    errors: u64,
    network: Times,
    decode: Times,
    draw: Times,
    here: Times,
    total: Times,
}

/// Runs until no more frames can come. Says on `ready` when it can take the first one.
pub fn show(
    window: Arc<Window>,
    size: &Size,
    method: Option<Method>,
    ready: oneshot::Sender<()>,
    frames: &Receiver<Arrived>,
    damaged: &Notify,
    board: &Board,
) -> Result<(), Box<dyn Error>> {
    let mut at = size.get();
    let mut player = Player::new(window, at, method)?;
    let mut said: Option<String> = None;
    // Something changed that is not on the screen yet.
    let mut due = false;
    say(&format!(
        "decoding on {} with {}",
        player.chip(),
        player.method()
    ));
    let _ = ready.send(());
    let mut report = Report::default();
    // Kept to draw it again when the window changes its size.
    let mut last: Option<Picture> = None;
    // After an error, only a keyframe can be decoded.
    let mut broken = false;
    loop {
        let first = match frames.recv_timeout(LOOK) {
            Ok(frame) => Some(frame),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let text = board.text(now());
        if said != text || at != size.get() {
            (said, at, due) = (text, size.get(), true);
            player.notice(said.as_deref(), at)?;
        }
        let Some(first) = first else {
            if due {
                due = !match &last {
                    Some(picture) => player.show(picture, at)?,
                    None => player.clear(at)?,
                };
            }
            continue;
        };
        // Every frame has to be decoded, but only the newest one is worth showing.
        let mut newest = None;
        for frame in std::iter::once(first).chain(frames.try_iter()) {
            report.frames += 1;
            if let Some(delay) = frame.delay {
                report.network.add(delay);
            }
            if broken && !frame.keyframe {
                continue;
            }
            let start = now();
            match player.decode(&frame.data) {
                Ok(Some(picture)) => {
                    report.decode.add(now().saturating_sub(start));
                    broken = false;
                    if newest.replace((picture, frame.at, frame.delay)).is_some() {
                        report.replaced += 1;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    // Said once for each time that it goes wrong, not for every frame.
                    if !broken {
                        say(&format!("a frame could not be decoded: {e}"));
                    }
                    report.errors += 1;
                    broken = true;
                    damaged.notify_one();
                }
            }
        }
        let Some((picture, arrived, delay)) = newest else {
            continue;
        };
        let start = now();
        if player.show(&picture, at)? {
            due = false;
            let end = now();
            report.shown += 1;
            report.draw.add(end.saturating_sub(start));
            let here = end.saturating_sub(arrived);
            report.here.add(here);
            if let Some(delay) = delay {
                report.total.add(delay + here);
            }
        } else {
            report.hidden += 1;
        }
        last = Some(picture);
    }
    report.print();
    Ok(())
}

impl Report {
    fn print(&self) {
        say(&format!(
            "{} frames arrived, {} shown, {} replaced by a newer one, {} not taken by the \
             desktop, {} decoding errors",
            self.frames, self.shown, self.replaced, self.hidden, self.errors
        ));
        for (name, times) in [
            ("shown on the host to arrived", &self.network),
            ("start decoding", &self.decode),
            ("finish decoding and draw", &self.draw),
            ("arrived to drawn", &self.here),
            ("shown on the host to drawn", &self.total),
        ] {
            if let Some(summary) = times.summary() {
                say(&format!("{name}: {summary}"));
            }
        }
    }
}
