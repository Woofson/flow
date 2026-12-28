//! The manager of the installed host on Windows. It has all rights and never talks to the
//! network. It starts the other parts with as few rights as they need, and does the one
//! thing for them that needs more: it switches the virtual display.

use std::{
    ffi::OsString,
    io::{self, BufRead, BufReader, PipeWriter, Read, Write},
    os::windows::io::OwnedHandle,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_core::display::DisplayMode;
use flow_platform_windows::{
    Error,
    installed::{self, Log},
    manager::{Question, answer},
    parts::{Doors, Ends, Part},
    power::{self, Place, Powered},
    rights::{SYSTEM, User, during},
    service::Event,
};

use crate::setup::NO_PROMPTS;

/// How often to look whether everything is as it should be.
const LOOK: Duration = Duration::from_millis(250);
/// The desktop part puts everything back in this time, or is ended.
const PATIENCE: Duration = Duration::from_secs(15);
/// The network part says goodbye in this time, or is ended.
const GOODBYE: Duration = Duration::from_secs(5);
const START: Duration = Duration::from_secs(20);
/// The same for a part that is only there for a while. Nobody can ask for anything else
/// meanwhile.
const SHORT: Duration = Duration::from_secs(5);
/// Parts that lived this long did not fail at the start.
const HEALTHY: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
/// About four minutes: a network can take long after the computer has started.
const TRIES: u32 = 12;
const LONGEST_LINE: u64 = 1000;

/// The desktop part says every second that it works. This many looks without a word from it
/// mean that it hangs.
const LOOKS: u32 = 40;

/// What the desktop part has said, for the thread that watches it.
#[derive(Default)]
struct Heard {
    /// The user wants the host to stop.
    stop: AtomicBool,
    /// It waits for an answer.
    waits: AtomicBool,
    /// Looks since its last word.
    silent: AtomicU32,
}

impl Heard {
    /// Call it with every look. Returns whether the desktop part hangs.
    fn hangs(&self) -> bool {
        !self.waits.load(Ordering::Relaxed) && self.silent.fetch_add(1, Ordering::Relaxed) >= LOOKS
    }

    fn during(&self, work: impl FnOnce() -> Result<(), Error>) -> Result<(), Error> {
        self.waits.store(true, Ordering::Relaxed);
        let result = work();
        self.silent.store(0, Ordering::Relaxed);
        self.waits.store(false, Ordering::Relaxed);
        result
    }
}

enum End {
    Stop,
    /// Somebody else is at the screen now, or nobody.
    Changed,
    Failed(String),
}

/// Runs until the service should stop. Returns false if the host cannot go on.
pub fn run(events: &Receiver<Event>) -> bool {
    let log = Arc::new(Log::new());
    // After the name of the command: these are for the parts.
    let options: Vec<_> = std::env::args_os().skip(2).collect();
    log.say("the manager started");
    let place = match installed::data_folder() {
        Ok(folder) => Place(folder),
        Err(e) => {
            log.say(&format!("there is no folder for the host: {e}"));
            return false;
        }
    };
    match place.clean_up() {
        Ok(Some(true)) => log.say("switched off the virtual display of an earlier run"),
        // Without the driver, clients hear that.
        Ok(_) | Err(Error::NoDriver) => {}
        Err(e) => log.say(&format!("the virtual display may still be on: {e}")),
    }
    crate::system::avoid_power_saving(|line| log.say(line));

    let mut failed = 0;
    loop {
        let start = Instant::now();
        let end = match User::at_the_screen() {
            Some(user) => with_user(&user, &options, &place, events, &log),
            None => without_user(&options, events, &log),
        };
        let why = match end.unwrap_or_else(|e| End::Failed(e.to_string())) {
            End::Stop => break,
            End::Changed => {
                failed = 0;
                continue;
            }
            End::Failed(why) => why,
        };
        if start.elapsed() > HEALTHY {
            failed = 0;
        }
        failed += 1;
        log.say(&format!("the host failed: {why}"));
        if failed >= TRIES {
            log.say("the host failed too often, and stops until somebody starts it again");
            return false;
        }
        if !pause(events, pause_after(failed)) {
            break;
        }
    }
    log.say("the manager stopped");
    true
}

fn pause_after(failed: u32) -> Duration {
    Duration::from_secs(1 << failed.clamp(1, 6).saturating_sub(1)).min(LONGEST_WAIT)
}

/// Returns false if the service should stop.
fn pause(events: &Receiver<Event>, time: Duration) -> bool {
    let start = Instant::now();
    while let Some(left) = time.checked_sub(start.elapsed()) {
        match events.recv_timeout(left) {
            Ok(Event::Session) => {}
            Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => return true,
        }
    }
    true
}

fn words<const N: usize>(first: [&str; N], options: &[OsString]) -> Vec<OsString> {
    let first = first.into_iter().map(OsString::from);
    first.chain(options.iter().cloned()).collect()
}

/// Runs only the network part, which tells clients that nobody is here.
fn without_user(options: &[OsString], events: &Receiver<Event>, log: &Arc<Log>) -> io::Result<End> {
    log.say("nobody is signed in at the screen");
    let (input, life) = io::pipe()?;
    // It says nothing there that matters.
    let (_silent, output) = io::pipe()?;
    let network = Network::start(
        &words(["network", "--nobody"], options),
        input.into(),
        output.into(),
        log,
    )?;
    let end = loop {
        match events.recv_timeout(LOOK) {
            Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => break End::Stop,
            _ => {}
        }
        if let Some(code) = network.part.ended() {
            break End::Failed(ended("network", code));
        }
        if User::at_the_screen().is_some() {
            break End::Changed;
        }
    };
    drop(life);
    if network.part.wait(GOODBYE).is_none() {
        network.part.kill();
    }
    Ok(end)
}

fn with_user(
    user: &User,
    options: &[OsString],
    place: &Place,
    events: &Receiver<Event>,
    log: &Arc<Log>,
) -> io::Result<End> {
    log.say("somebody is signed in at the screen");
    let doors = Doors::new(&user.sid).map_err(during("make the pipes"))?;
    let desktop = Part::desktop(user, &words(["desktop", "--link", &doors.name], options))
        .map_err(during("start the desktop part"))?;
    let ends = doors.open(&desktop, START).inspect_err(|_| desktop.kill());
    let ends = ends.map_err(during("open the pipes"))?;
    let Ends {
        show,
        orders,
        log: lines,
        ask,
        life,
    } = ends;
    let _ = copy_lines(lines, log);
    let network = Network::start(&words(["network"], options), show, orders, log);
    let network = Arc::new(network.inspect_err(|_| desktop.kill())?);
    let heard = Arc::new(Heard::default());
    let helper = Helper {
        session: user.session,
        options: options.to_vec(),
        network: network.clone(),
        log: log.clone(),
        protected: None,
    };
    let screen = answers(ask, place, helper, &heard).inspect_err(|_| desktop.kill())?;

    let mut look = Instant::now();
    let end = loop {
        let event = events.recv_timeout(LOOK);
        if matches!(event, Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected))
            || heard.stop.load(Ordering::Relaxed)
        {
            break End::Stop;
        }
        // If one ends, so does the other. The first one says why.
        let ended = network
            .part
            .ended()
            .map(|code| ended("network", code))
            .or_else(|| desktop.ended().map(|code| ended("desktop", code)));
        if ended.is_some() || event.is_ok() || look.elapsed() > Duration::from_secs(2) {
            look = Instant::now();
            if !User::at_the_screen().is_some_and(|now| now.is(user)) {
                break End::Changed;
            }
        }
        if let Some(why) = ended {
            break End::Failed(why);
        }
        if event.is_err() && heard.hangs() {
            desktop.kill();
            break End::Failed("the desktop part hangs".into());
        }
    };

    // It tells the client, brings the screens back and ends. Then the network part does.
    drop(life);
    if desktop.wait(PATIENCE).is_none() {
        log.say("the desktop part does not end by itself");
        desktop.kill();
    }
    if network.part.wait(GOODBYE).is_none() {
        network.part.kill();
    }
    // The display is off after this, whatever happened.
    let _ = screen.join();
    Ok(end)
}

fn ended(part: &str, code: u32) -> String {
    format!("the {part} part ended with code {code:#x}")
}

struct Network {
    part: Part,
    /// Tells it about the protected part.
    others: PipeWriter,
}

impl Network {
    fn start(
        options: &[OsString],
        input: OwnedHandle,
        output: OwnedHandle,
        log: &Arc<Log>,
    ) -> io::Result<Self> {
        let (lines, errors) = io::pipe()?;
        copy_lines(lines, log)?;
        let (theirs, others) = io::pipe()?;
        // Our copies of what it uses are gone after this, so that the end of one part is
        // seen by the other.
        let part = Part::network(options, [&input, &output, &errors.into(), &theirs.into()])
            .map_err(during("start the network part"))?;
        Ok(Self { part, others })
    }
}

/// Starts parts with all rights, when Windows shows something that only the system itself
/// can see.
struct Helper {
    session: u32,
    options: Vec<OsString>,
    network: Arc<Network>,
    log: Arc<Log>,
    protected: Option<Protected>,
}

struct Protected {
    part: Part,
    /// It ends when this is gone.
    life: OwnedHandle,
}

impl Helper {
    /// Does nothing if the protected part is there already.
    fn protected(&mut self) -> io::Result<()> {
        if let Some(old) = &self.protected {
            match old.part.ended() {
                None => return Ok(()),
                Some(0) => {}
                Some(code) => self.log.say(&ended("protected", code)),
            }
            self.protected = None;
        }
        let doors = Doors::new(SYSTEM)?;
        let options = words(["protected", "--link", &doors.name], &self.options);
        let part =
            Part::protected(self.session, &options).map_err(during("start the protected part"))?;
        let ends = doors.open(&part, SHORT).inspect_err(|_| part.kill())?;
        copy_lines(ends.log, &self.log)?;
        let network = &self.network;
        let input = network.part.give(&ends.show)?;
        let output = network.part.give(&ends.orders)?;
        writeln!(&network.others, "{input} {output}")?;
        self.log.say("the protected part has the screen");
        let life = ends.life;
        self.protected = Some(Protected { part, life });
        Ok(())
    }

    fn only_virtual(&self, mode: DisplayMode) -> io::Result<()> {
        let options = ["only-virtual".into(), mode.to_string().into()];
        let part = Part::protected(self.session, &options)?;
        match part.wait(SHORT) {
            Some(0) => Ok(()),
            Some(code) => Err(io::Error::other(ended("protected", code))),
            None => {
                part.kill();
                Err(io::Error::other("the screens could not be changed in time"))
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(Protected { part, life }) = self.protected.take() {
            drop(life);
            if part.wait(SHORT).is_none() {
                part.kill();
            }
        }
    }
}

/// Writes down what a part says, until it ends.
fn copy_lines(from: impl Read + Send + 'static, log: &Arc<Log>) -> io::Result<()> {
    let log = log.clone();
    thread::Builder::new().name("log".into()).spawn(move || {
        let mut from = BufReader::new(from);
        loop {
            let mut line = Vec::new();
            match from
                .by_ref()
                .take(LONGEST_LINE)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&line);
                    let line = line.trim_end();
                    log.say(line.strip_prefix("remote-host: ").unwrap_or(line));
                }
            }
        }
    })?;
    Ok(())
}

/// Does what the desktop part asks for. When that is gone, the display is switched off.
fn answers(
    mut ask: std::fs::File,
    place: &Place,
    mut helper: Helper,
    heard: &Arc<Heard>,
) -> io::Result<JoinHandle<()>> {
    let (place, log, heard) = (place.clone(), helper.log.clone(), heard.clone());
    // Whatever the desktop part says.
    let prompts = !helper.options.iter().any(|o| o == NO_PROMPTS);
    thread::Builder::new().name("screen".into()).spawn(move || {
        let mut screen: Option<Powered> = None;
        let mut work = |question| {
            match question {
                Question::On(mode) => {
                    screen = None;
                    screen = Some(Powered::on(&place, mode)?);
                }
                Question::Off => match &mut screen {
                    // It is kept if this fails, for another try.
                    Some(on) => {
                        on.off()?;
                        screen = None;
                    }
                    None => {
                        let cleaned = place.clean_up()? == Some(true);
                        if !cleaned && power::is_on()? {
                            return Err(Error::AlreadyOn);
                        }
                    }
                },
                Question::Only(mode) => helper.only_virtual(mode)?,
                Question::Protected if prompts => helper.protected()?,
                Question::Protected => {
                    return Err(Error::Manager("that was switched off".into()));
                }
                Question::Alive => {}
                Question::Stop => {
                    log.say("the user stops the host");
                    heard.stop.store(true, Ordering::Relaxed);
                }
            }
            Ok(())
        };
        let result = answer(&mut ask, |question| heard.during(|| work(question)));
        if let Err(e) = result {
            log.say(&format!("the desktop part asks for nothing more: {e}"));
        }
        drop(helper);
        if let Some(mut screen) = screen {
            log.say("the desktop part left the virtual display on");
            if let Err(e) = screen.off() {
                log.say(&format!("the virtual display may still be on: {e}"));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_that_says_nothing_hangs() {
        let heard = Heard::default();
        assert!((0..LOOKS).all(|_| !heard.hangs()));
        assert!(heard.hangs());
        // However long the answer takes, that is not its fault.
        let answer = heard.during(|| {
            assert!((0..LOOKS * 2).all(|_| !heard.hangs()));
            Ok(())
        });
        assert!(answer.is_ok());
        assert!((0..LOOKS).all(|_| !heard.hangs()));
        assert!(heard.hangs());
    }

    #[test]
    fn it_waits_longer_each_time_but_never_long() {
        let waits: Vec<_> = (1..=8).map(|n| pause_after(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        let all: Duration = (1..TRIES).map(pause_after).sum();
        assert!((120..300).contains(&all.as_secs()));
    }
}
