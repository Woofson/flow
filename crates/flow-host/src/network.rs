//! The network part of the host, which runs as a program of its own. It has the key of this
//! host and the list of clients, and is the only part that strangers can reach. It never
//! sees the screen, only the encoded pictures.

use std::{
    error::Error,
    net::SocketAddr,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Datagrams, Host, Offer, Session, Visit},
    identity::Fingerprint,
    link::{NetworkEnd, Nudge, ScreenEnd},
    live::{Ended, Live, NOBODY, Now, Report},
};
use flow_proto::control::{Capability, System};
use tokio::sync::Semaphore;

use crate::{
    keys::{Client, Keys},
    pairing, say, system,
};

/// Connections that are being set up at once. Others have to try again.
const MAX_UNFINISHED: usize = 16;
/// So that strangers cannot fill the log: this many lines in this time.
const LOG_LINES: u32 = 10;
const LOG_PERIOD: Duration = Duration::from_secs(10);
/// It says goodbye to the client and ends by itself in this time.
const PATIENCE: Duration = Duration::from_secs(4);
/// After so many failures in a row, a list that cannot be read ends the session.
const MAX_UNREAD: u32 = 3;

pub struct Options {
    pub listen: SocketAddr,
    /// The highest bitrate in bits per second.
    pub max_bits: u32,
    /// What clients can do here, besides watching.
    pub capabilities: Vec<Capability>,
    /// What clients call this host.
    pub name: String,
    /// What runs on it.
    pub system: System,
}

/// The network part, as the other part sees it. Dropping it ends it.
pub struct Network {
    /// `None` only while this ends.
    end: Option<ScreenEnd>,
    program: Child,
}

impl Network {
    /// Starts it with the options that this program got, and waits until it listens.
    pub fn start(now: Now) -> Result<Self, Box<dyn Error>> {
        let mut command = Command::new(std::env::current_exe()?);
        // Everything after the name of the command, which clap has checked.
        command.arg("network").args(std::env::args_os().skip(2));
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        system::tray::keep_apart(&mut command);
        let mut program = command.spawn()?;
        let (Some(input), Some(output)) = (program.stdout.take(), program.stdin.take()) else {
            unreachable!("both were asked for");
        };
        let network = Self {
            end: Some(ScreenEnd::new(input, output, now)?),
            program,
        };
        network.end().ready()?;
        Ok(network)
    }

    pub fn end(&self) -> &ScreenEnd {
        self.end.as_ref().expect("only `drop` takes it")
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        // It ends when it hears nothing more.
        self.end = None;
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            if !matches!(self.program.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.program.kill();
        let _ = self.program.wait();
    }
}

/// Runs in the program of the network part, until the other part is gone or the host stops.
pub fn run(
    end: &NetworkEnd,
    options: &Options,
    keys: &Keys,
    now: Now,
) -> Result<(), Box<dyn Error>> {
    let result = listen(end, options, keys, now);
    if end.is_changing() {
        // The manager writes it down.
        return result;
    }
    if let Err(error) = &result {
        // The other part tells the user.
        end.failed(&error.to_string())?;
    }
    Ok(())
}

fn listen(
    end: &NetworkEnd,
    options: &Options,
    keys: &Keys,
    now: Now,
) -> Result<(), Box<dyn Error>> {
    let identity = keys.identity()?;
    let count = keys.clients()?.len();
    let runtime = tokio::runtime::Runtime::new()?;
    let _inside = runtime.enter();
    let offer = Offer::new([&[Capability::HEVC], &options.capabilities[..]].concat());
    let name = identity.fingerprint();
    // Read again for every connection, so that a change works at once. A list that
    // cannot be read lets nobody in.
    let (list, all) = (keys.clone(), offer.clone());
    let offers = move |key: &Fingerprint| Some(find(&list, *key).ok()??.rights.limit(&all));
    let host = Host::listen_with(options.listen, identity, offers)?;
    let list = keys.clone();
    let host = Arc::new(host.pairs_while(move || pairing::is_open(&list)));
    say(&format!("this host has the key {name}"));
    say(&format!("approved clients: {count}"));
    say(&format!("listening on {}", host.address()?));
    end.ready()?;

    let (ready, clients) = mpsc::channel();
    let accepting = runtime.spawn(accept(
        host.clone(),
        keys.clone(),
        ready,
        options.max_bits,
        end.nobody(),
        now,
        end.nudge(),
    ));
    while !end.is_closed() {
        let mut live = match clients.recv_timeout(Duration::from_millis(50)) {
            Ok(live) => live,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err("no more clients can come".into()),
        };
        if live.end_reason().is_some() {
            continue;
        }
        let key = live.peer.key;
        say(&format!("streaming {} to {key}", live.mode));
        live.introduce(&options.name, &options.system);
        let (list, all, had) = (keys.clone(), offer.clone(), live.offered.clone());
        let mut unread = 0;
        live.ends_if(move || {
            let client = find(&list, key).inspect_err(|e| {
                if unread == 0 {
                    say(&format!("the list of clients cannot be read: {e}"));
                }
            });
            // Somebody may be writing it.
            unread = if client.is_err() { unread + 1 } else { 0 };
            let why = may_not_stay(client.ok(), unread, &all, &had)?;
            say(&format!("ending the session of {key}: {why}"));
            Some(why.to_owned())
        });
        let start = Instant::now();
        let Ok((ended, report)) = live.relay(end, &name_of(key, keys)) else {
            break;
        };
        print(&report, start.elapsed());
        match ended {
            Ended::Gone(reason) => say(&format!("{key} is gone: {reason}")),
            Ended::Here(reason) => say(&format!("{key} was told: {reason}")),
        }
    }
    accepting.abort();
    host.close();
    Ok(())
}

fn find(list: &Keys, key: Fingerprint) -> Result<Option<Client>, Box<dyn Error>> {
    Ok(list.clients()?.into_iter().find(|c| c.key == key))
}

/// Why a client has to go during its session, if so. `client` is what the list says now, or
/// `None` if it could not be read, `unread` times in a row. The client was offered `had`.
fn may_not_stay(
    client: Option<Option<Client>>,
    unread: u32,
    all: &Offer,
    had: &[Capability],
) -> Option<&'static str> {
    match client {
        None if unread < MAX_UNREAD => None,
        None => Some("the host cannot read its list of clients"),
        Some(None) => Some("the host has removed this computer from its list"),
        Some(Some(client)) if client.rights.limit(all).capabilities != had => {
            Some("the host has changed what this computer may do. Connect again")
        }
        Some(Some(_)) => None,
    }
}

/// The name that the user gave this client, or the start of its key, and whether it may only
/// watch.
fn name_of(key: Fingerprint, list: &Keys) -> String {
    let client = find(list, key).ok().flatten();
    let watches = client.as_ref().is_some_and(|c| !c.rights.control);
    let name = client.map(|c| c.name).filter(|name| !name.is_empty());
    let name = name.unwrap_or_else(|| key.to_string().chars().take(8).collect());
    if watches {
        format!("{name} (watches)")
    } else {
        name
    }
}

/// The client that has the screen, or is about to get it.
type Current = Arc<Mutex<Option<(Fingerprint, Datagrams)>>>;

async fn accept(
    host: Arc<Host>,
    keys: Keys,
    ready: mpsc::Sender<Live>,
    max_bits: u32,
    nobody: Arc<AtomicBool>,
    now: Now,
    nudge: Nudge,
) {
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
        let (nudge, nobody, keys) = (nudge.clone(), nobody.clone(), keys.clone());
        tokio::spawn(async move {
            let result = attempt.meet().await;
            let session = match result {
                Ok(Visit::Session(session)) => session,
                Ok(Visit::Pairing(guest)) => {
                    let key = guest.key;
                    let what = pairing::relay(&keys, guest).await;
                    return log.say(&format!("{address} {what}, key {key}"));
                }
                Err(error) => return log.say(&format!("{address} turned away: {error}")),
            };
            drop(place);
            let key = session.peer.key;
            if nobody.load(Ordering::Relaxed) {
                session.refuse(NOBODY).await;
                return log.say(&format!("{address} turned away: nobody is here, key {key}"));
            }
            let Some(session) = admit(session, &current).await else {
                return log.say(&format!(
                    "{address} turned away: the host is in use, key {key}"
                ));
            };
            say(&format!(
                "{address} connected, {} the mouse and keyboard, key {key}",
                if session.offered.contains(&Capability::INPUT) {
                    "with"
                } else {
                    "without"
                }
            ));
            match Live::begin(session, max_bits, now, nudge).await {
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
        ("to the network part", &report.hand_over),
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
    use flow_core::rights::Rights;

    use super::*;

    #[test]
    fn a_client_stays_only_while_nothing_changes() {
        let key = flow_core::identity::Identity::generate()
            .unwrap()
            .0
            .fingerprint();
        let client = |rights| {
            let name = String::new();
            Some(Some(Client { key, name, rights }))
        };
        let all = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
        let had = &all.capabilities;
        let watch = [Capability::HEVC];
        let why = |client, unread, had: &[Capability]| may_not_stay(client, unread, &all, had);
        assert_eq!(why(client(Rights::ALL), 0, had), None);
        assert_eq!(why(client(Rights::WATCH), 0, &watch), None);
        assert!(
            why(client(Rights::WATCH), 0, had)
                .unwrap()
                .contains("changed")
        );
        assert!(
            why(client(Rights::ALL), 0, &watch)
                .unwrap()
                .contains("changed")
        );
        assert!(why(Some(None), 0, had).unwrap().contains("removed"));
        assert_eq!(why(None, 1, had), None);
        assert!(why(None, MAX_UNREAD, had).unwrap().contains("read"));
    }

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
