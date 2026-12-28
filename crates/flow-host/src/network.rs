//! The network part of the host, which runs as a program of its own. It has the key of this
//! host and the list of clients, and is the only part that strangers can reach. It never
//! sees the screen, only the encoded pictures.

use std::{
    error::Error,
    io::{self, Read, Write},
    net::SocketAddr,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Datagrams, Host, Offer, Session},
    identity::Fingerprint,
    link::{NetworkEnd, Nudge, Others, ScreenEnd},
    live::{Ended, Live, Now, Report},
};
use flow_proto::control::Capability;
use tokio::sync::Semaphore;

use crate::{keys::Keys, say, system};

/// Connections that are being set up at once. Others have to try again.
const MAX_UNFINISHED: usize = 16;
/// So that strangers cannot fill the log: this many lines in this time.
const LOG_LINES: u32 = 10;
const LOG_PERIOD: Duration = Duration::from_secs(10);
/// It says goodbye to the client and ends by itself in this time.
const PATIENCE: Duration = Duration::from_secs(4);

pub struct Options {
    /// Clients only hear that nobody is signed in here.
    pub nobody: bool,
    pub listen: SocketAddr,
    /// The highest bitrate in bits per second.
    pub max_bits: u32,
    /// What clients can do here, besides watching.
    pub capabilities: Vec<Capability>,
    /// What clients call this host.
    pub name: String,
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

/// Runs in the program of the network part. Returns when the other part is gone. `others`
/// can bring more parts, which have the screen for a while.
pub fn run(
    options: &Options,
    keys: &Keys,
    now: Now,
    others: impl FnOnce(Others) -> io::Result<()>,
) -> Result<(), Box<dyn Error>> {
    let (input, output) = system::pipes()?;
    connect(input, output, options, keys, now, others)
}

fn connect(
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
    options: &Options,
    keys: &Keys,
    now: Now,
    others: impl FnOnce(Others) -> io::Result<()>,
) -> Result<(), Box<dyn Error>> {
    let end = NetworkEnd::new(input, output)?;
    others(end.others())?;
    let result = listen(&end, options, keys, now);
    if let Err(error) = &result {
        // The other part tells the user, if there is one.
        end.failed(&error.to_string())?;
    }
    if options.nobody { result } else { Ok(()) }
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
    let list = keys.clone();
    let approved = move |key: &Fingerprint| {
        list.clients()
            .is_ok_and(|clients| clients.iter().any(|c| c.key == *key))
    };
    let host = Arc::new(Host::listen(options.listen, identity, offer, approved)?);
    say(&format!("this host has the key {name}"));
    say(&format!("approved clients: {count}"));
    say(&format!("listening on {}", host.address()?));
    end.ready()?;

    let (ready, clients) = mpsc::channel();
    let accepting = runtime.spawn(accept(
        host.clone(),
        ready,
        options.max_bits,
        options.nobody,
        now,
        end.nudge(),
    ));
    while !end.is_closed() {
        let live = match clients.recv_timeout(Duration::from_millis(50)) {
            Ok(live) => live,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err("no more clients can come".into()),
        };
        if live.end_reason().is_some() {
            continue;
        }
        let key = live.peer.key;
        say(&format!("streaming {} to {key}", live.mode));
        live.introduce(&options.name);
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

/// The name that the user gave this client, or the start of its key.
fn name_of(key: Fingerprint, list: &Keys) -> String {
    let clients = list.clients().unwrap_or_default();
    let name = clients.into_iter().find(|c| c.key == key).map(|c| c.name);
    name.filter(|name| !name.is_empty())
        .unwrap_or_else(|| key.to_string().chars().take(8).collect())
}

/// The client that has the screen, or is about to get it.
type Current = Arc<Mutex<Option<(Fingerprint, Datagrams)>>>;

async fn accept(
    host: Arc<Host>,
    ready: mpsc::Sender<Live>,
    max_bits: u32,
    nobody: bool,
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
        let nudge = nudge.clone();
        tokio::spawn(async move {
            let result = attempt.finish().await;
            drop(place);
            let session = match result {
                Ok(session) => session,
                Err(error) => return log.say(&format!("{address} turned away: {error}")),
            };
            let key = session.peer.key;
            if nobody {
                session.refuse("nobody is signed in on that computer").await;
                return log.say(&format!("{address} turned away: nobody is here, key {key}"));
            }
            let Some(session) = admit(session, &current).await else {
                return log.say(&format!(
                    "{address} turned away: the host is in use, key {key}"
                ));
            };
            say(&format!("{address} connected, key {key}"));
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
