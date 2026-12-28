//! Waits for clients and streams to one of them at a time, the same on every platform.

use std::{
    error::Error,
    net::SocketAddr,
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    },
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Datagrams, Host, Offer, Session},
    identity::Fingerprint,
    live::{End, Live, Now, Report},
    tray::{Choice, Status},
};
use flow_proto::control::Capability;
use tokio::sync::Semaphore;

use crate::{icon::Icon, keys::Keys, say};

/// Connections that are being set up at once. Others have to try again.
const MAX_UNFINISHED: usize = 16;
/// So that strangers cannot fill the log: this many lines in this time.
const LOG_LINES: u32 = 10;
const LOG_PERIOD: Duration = Duration::from_secs(10);

pub struct Options {
    pub listen: SocketAddr,
    /// The highest bitrate in bits per second.
    pub max_bits: u32,
    pub test_picture: bool,
    /// The test picture answers to a key.
    pub key_test: bool,
    /// Show an icon with a menu.
    pub icon: bool,
    /// What clients can do here, besides watching.
    pub capabilities: Vec<Capability>,
    /// What clients call this host.
    pub name: String,
}

/// Serves clients until a stop is requested. `show` sets up a screen for one client,
/// streams it, and puts everything back.
pub fn serve(
    options: &Options,
    keys: Keys,
    stopped: &Receiver<()>,
    now: Now,
    mut show: impl FnMut(
        &mut Live,
        &mut dyn FnMut() -> bool,
        &mut Report,
    ) -> Result<End, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let identity = keys.identity()?;
    let count = keys.clients()?.len();
    let runtime = tokio::runtime::Runtime::new()?;
    let _inside = runtime.enter();
    let offer = Offer::new([&[Capability::HEVC], &options.capabilities[..]].concat());
    let name = identity.fingerprint();
    // Read again for every connection, so that a change works at once. A list that
    // cannot be read lets nobody in.
    let list = keys.clone();
    let approved = move |key: &Fingerprint| {
        keys.clients()
            .is_ok_and(|clients| clients.iter().any(|c| c.key == *key))
    };
    let host = Arc::new(Host::listen(options.listen, identity, offer, approved)?);
    say(&format!("this host has the key {name}"));
    say(&format!("approved clients: {count}"));
    say(&format!("listening on {}", host.address()?));

    let (ready, clients) = mpsc::channel();
    let accepting = runtime.spawn(accept(host.clone(), ready, options.max_bits, now));
    let icon = options.icon.then(Icon::start).transpose();
    let mut icon = icon.unwrap_or_else(|e| {
        say(&format!("there is no icon: {e}"));
        None
    });
    let mut quit = false;
    while !quit {
        quit = !matches!(stopped.try_recv(), Err(TryRecvError::Empty));
        // Without a client, there is only one thing to choose.
        quit |= icon.as_ref().and_then(Icon::choice) == Some(Choice::Stop);
        let mut live = match clients.recv_timeout(Duration::from_millis(50)) {
            Ok(live) => live,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err("the network part ended".into()),
        };
        if quit || live.end_reason().is_some() {
            continue;
        }
        let (key, mode) = (live.peer.key, live.mode);
        say(&format!("streaming {mode} to {key}"));
        live.introduce(&options.name);
        let start = Instant::now();
        let mut report = Report::default();
        if let Some(icon) = &mut icon {
            icon.show(&Status::connected(&name_of(key, &list)));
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
        let result = show(&mut live, &mut stop, &mut report);
        print(&report, start.elapsed());
        match result {
            Ok(End::Gone(reason)) => say(&format!("{key} is gone: {reason}")),
            Ok(End::Stopped) if quit => live.end("the host stopped"),
            Ok(End::Stopped) => {
                say(&format!("{key} was disconnected here"));
                live.end("somebody at the host ended the session");
            }
            Err(error) => {
                say(&format!("error: {error}"));
                live.end(&format!("the host could not go on: {error}"));
            }
        }
        if let Some(icon) = &mut icon {
            icon.show(&Status::Waiting);
        }
    }
    accepting.abort();
    host.close();
    Ok(())
}

/// The name that the user gave this client, or the start of its key.
fn name_of(key: Fingerprint, list: &Keys) -> String {
    let clients = list.clients().unwrap_or_default();
    let name = clients.into_iter().find(|c| c.key == key).map(|c| c.name);
    name.filter(|name| !name.is_empty())
        .unwrap_or_else(|| key.to_string().chars().take(8).collect())
}

/// The client that has the screen, or is about to get it.
type Current = Arc<Mutex<Option<(Fingerprint, Datagrams)>>>;

async fn accept(host: Arc<Host>, ready: mpsc::Sender<Live>, max_bits: u32, now: Now) {
    let unfinished = Arc::new(Semaphore::new(MAX_UNFINISHED));
    let current = Current::default();
    let log = Arc::new(Log::default());
    while let Some(attempt) = host.next().await {
        let address = attempt.address();
        let Ok(place) = unfinished.clone().try_acquire_owned() else {
            log.say(&format!("{address} turned away: too many connections"));
            continue;
        };
        let (current, log, ready) = (current.clone(), log.clone(), ready.clone());
        tokio::spawn(async move {
            let result = attempt.finish().await;
            drop(place);
            let session = match result {
                Ok(session) => session,
                Err(error) => return log.say(&format!("{address} turned away: {error}")),
            };
            let key = session.peer.key;
            let Some(session) = admit(session, &current).await else {
                return log.say(&format!(
                    "{address} turned away: the host is in use, key {key}"
                ));
            };
            say(&format!("{address} connected, key {key}"));
            match Live::begin(session, max_bits, now).await {
                // Fails only while the host is stopping.
                Ok(live) => drop(ready.send(live)),
                Err(error) => log.say(&format!("{address} did not start: {error}")),
            }
        });
    }
}

/// Makes this the current client if there is no other one. A client that connects again
/// replaces its old connection, which may not know yet that it is broken.
async fn admit(session: Session, current: &Current) -> Option<Session> {
    let in_use = {
        let mut current = current.lock().unwrap_or_else(PoisonError::into_inner);
        let old =
            current.take_if(|(key, old)| *key == session.peer.key || old.end_reason().is_some());
        if let Some((_, old)) = old {
            old.close();
        }
        if current.is_none() {
            *current = Some((session.peer.key, session.datagrams.clone()));
            false
        } else {
            true
        }
    };
    if in_use {
        session.refuse("another computer is using this host").await;
        return None;
    }
    Some(session)
}

/// Writes only some lines when very many come.
struct Log(Mutex<(Instant, u32)>);

impl Default for Log {
    fn default() -> Self {
        Self(Mutex::new((Instant::now(), 0)))
    }
}

impl Log {
    fn say(&self, line: &str) {
        if let Some(missing) = self.admit(Instant::now()) {
            if missing > 0 {
                say(&format!("{missing} more lines like these were left out"));
            }
            say(line);
        }
    }

    /// `None` if this line is one too many. Otherwise how many were left out before it.
    fn admit(&self, now: Instant) -> Option<u32> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (start, count) = *state;
        if now.duration_since(start) >= LOG_PERIOD {
            *state = (now, 1);
            return Some(count.saturating_sub(LOG_LINES));
        }
        state.1 = count.saturating_add(1);
        (count < LOG_LINES).then_some(0)
    }
}

fn print(report: &Report, elapsed: Duration) {
    let seconds = elapsed.as_secs_f64();
    let megabits = |bits: f64| bits / 1e6;
    say(&format!(
        "sent {} frames in {seconds:.1} s, {} of them keyframes",
        report.frames, report.keyframes
    ));
    say(&format!(
        "skipped because the network was busy: {}",
        report.skipped
    ));
    if report.left_out > 0 {
        say(&format!(
            "left out because the client cannot show as many: {}",
            report.left_out
        ));
    }
    say(&format!(
        "video {:.1} Mbit/s on average; the limit was {:.1} at the end and {:.1} at the lowest",
        megabits(report.bytes as f64 * 8.0 / seconds),
        megabits(report.last.into()),
        megabits(report.lowest.into())
    ));
    for (name, times) in [
        ("capture", &report.capture),
        ("wait for the encoder", &report.wait),
        ("copy on the GPU", &report.copy),
        ("encode", &report.encode),
        ("send", &report.send),
        ("shown or captured to sent", &report.total),
    ] {
        if let Some(summary) = times.summary() {
            say(&format!("{name}: {summary}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_leaves_lines_out_and_says_so() {
        let log = Log::default();
        let start = Instant::now();
        let shown = (0..100).filter(|_| log.admit(start).is_some()).count();
        assert_eq!(shown, LOG_LINES as usize);
        assert_eq!(log.admit(start + LOG_PERIOD), Some(90));
        assert_eq!(log.admit(start + LOG_PERIOD * 2), Some(0));
    }
}
