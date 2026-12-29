//! The manager of the installed host on Windows. It has all rights and never talks to the
//! network. It starts the other parts with as few rights as they need, and does the one
//! thing for them that needs more: it switches the virtual display.

use std::{
    ffi::OsString,
    fs::File,
    io::{self, BufRead, BufReader, PipeWriter, Read, Write},
    os::windows::io::OwnedHandle,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_core::display::DisplayMode;
use flow_platform_windows::{
    Error, ctrl_alt_del,
    installed::{self, Log},
    manager::{Question, answer},
    parts::{Doors, News, Part},
    power::{self, Place, Powered},
    rights::{SYSTEM, User, during},
    service::Event,
};

use crate::setup::{NO_PROMPTS, VIEW_ONLY};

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
/// Signing in takes no longer than this after the client has left.
const RECENTLY: Duration = Duration::from_secs(60);

/// What the desktop part has said, for the thread that watches it.
#[derive(Default)]
struct Heard {
    /// The user wants the host to stop.
    stop: AtomicBool,
    /// It waits for an answer.
    waits: AtomicBool,
    /// Looks since its last word.
    silent: AtomicU32,
    /// The computer was locked after somebody signed in from far away.
    locked: AtomicBool,
    /// A client has the screen, or when the last one had it.
    client: Mutex<Client>,
}

#[derive(Clone, Copy, Default)]
enum Client {
    #[default]
    Never,
    Now,
    Until(Instant),
}

impl Heard {
    fn client(&self) -> MutexGuard<'_, Client> {
        self.client.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn client_left(&self) {
        let mut client = self.client();
        if matches!(*client, Client::Now) {
            *client = Client::Until(Instant::now());
        }
    }

    /// When a client last had the screen, if there was one.
    fn client_seen(&self) -> Option<Instant> {
        match *self.client() {
            Client::Never => None,
            Client::Now => Some(Instant::now()),
            Client::Until(when) => Some(when),
        }
    }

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

/// Whether somebody has signed in from far away, and the computer was not locked since then.
#[derive(Default)]
struct Afar {
    /// When a client last had the screen.
    client: Option<Instant>,
    /// Who had the screen last: the session and the user, if one was signed in.
    last: Option<(u32, Option<String>)>,
    /// Whose desktop has to be locked.
    open: Option<(u32, String)>,
}

impl Afar {
    /// To be called before a part with the screen starts. Returns whether this user may have
    /// signed in from far away.
    ///
    /// Whoever signs in while a client has the screen, or shortly after, may be that client.
    /// That is so after the sign-in screen, and after the lock screen of somebody else too.
    fn begins(&mut self, session: u32, user: Option<&str>) -> bool {
        let user = user.map(str::to_owned);
        let new = Some((session, user.clone()));
        let is_new = self.last != new;
        self.last = new;
        let Some(user) = user.map(|user| (session, user)) else {
            return false;
        };
        if is_new && self.client.is_some_and(|at| at.elapsed() < RECENTLY) {
            self.open = Some(user.clone());
        }
        self.open.as_ref() == Some(&user)
    }

    /// To be called when it has ended.
    fn ended(&mut self, heard: &Heard) {
        self.client = heard.client_seen().or(self.client);
        if heard.locked.load(Ordering::Relaxed) {
            self.open = None;
        }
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

    // Clients stay connected while the part with the screen changes, so this one stays.
    let mut network: Option<Arc<Network>> = None;
    let may_sign_in = !options.iter().any(|o| o == NO_PROMPTS);
    let mut afar = Afar::default();
    let mut failed = 0;
    loop {
        let start = Instant::now();
        let mut part = || -> io::Result<End> {
            if network.as_ref().is_none_or(|n| n.part.ended().is_some()) {
                network = Some(Arc::new(Network::start(&options, &log)?));
            }
            let network = network.as_ref().expect("it was just started");
            let Some(whose) = Whose::now() else {
                let stop = !pause(events, LOOK);
                return Ok(if stop { End::Stop } else { End::Changed });
            };
            if matches!(whose, Whose::Nobody(_)) && !may_sign_in {
                return without_screen(network, events, &log);
            }
            let from_afar = afar.begins(whose.session(), whose.user());
            let heard = Arc::new(Heard::default());
            let both = (network, &log);
            let end = with_screen(&whose, &options, from_afar, &place, events, both, &heard);
            afar.ended(&heard);
            end
        };
        let end = part();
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
    // It tells the client.
    drop(network);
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

/// Without the protected part, the client could not see what it brings up.
fn may_ctrl_alt_del(options: &[OsString]) -> bool {
    !options.iter().any(|o| o == NO_PROMPTS || o == VIEW_ONLY)
}

/// Runs only the network part, which tells clients that nobody is here.
fn without_screen(network: &Network, events: &Receiver<Event>, log: &Arc<Log>) -> io::Result<End> {
    log.say("nobody is signed in at the screen, and clients may not do that");
    network.tell(News::Nobody)?;
    loop {
        match events.recv_timeout(LOOK) {
            Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(End::Stop),
            _ => {}
        }
        if let Some(code) = network.part.ended() {
            return Ok(End::Failed(ended("network", code)));
        }
        if User::at_the_screen().is_some() {
            return Ok(End::Changed);
        }
    }
}

/// Who the screen belongs to.
enum Whose {
    User(User),
    /// It shows the sign-in screen, in this session.
    Nobody(u32),
}

impl Whose {
    fn now() -> Option<Self> {
        let user = User::at_the_screen().map(Self::User);
        user.or_else(|| User::session_at_the_screen().map(Self::Nobody))
    }

    fn is(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::User(one), Self::User(other)) => one.is(other),
            (Self::Nobody(one), Self::Nobody(other)) => one == other,
            _ => false,
        }
    }

    fn user(&self) -> Option<&str> {
        match self {
            Self::User(user) => Some(&user.sid),
            Self::Nobody(_) => None,
        }
    }

    fn session(&self) -> u32 {
        match self {
            Self::User(user) => user.session,
            Self::Nobody(session) => *session,
        }
    }
}

/// Runs the part that has the screen, for as long as that belongs to the same user or to
/// nobody.
fn with_screen(
    whose: &Whose,
    options: &[OsString],
    from_afar: bool,
    place: &Place,
    events: &Receiver<Event>,
    (network, log): (&Arc<Network>, &Arc<Log>),
    heard: &Arc<Heard>,
) -> io::Result<End> {
    let (name, reader) = match whose {
        Whose::User(user) => ("desktop", user.sid.as_str()),
        Whose::Nobody(_) => ("sign-in", SYSTEM),
    };
    log.say(match whose {
        Whose::User(_) => "somebody is signed in at the screen",
        Whose::Nobody(_) => "nobody is signed in at the screen",
    });
    let doors = Doors::new(reader).map_err(during("make the pipes"))?;
    let mut line = words([name, "--link", &doors.name], options);
    if from_afar {
        line.push("--from-afar".into());
    }
    let screen = match whose {
        Whose::User(user) => Part::desktop(user, &line),
        Whose::Nobody(session) => Part::protected(*session, &line),
    };
    let screen = screen.map_err(during("start the part with the screen"))?;
    let ends = doors.open(&screen, START).inspect_err(|_| screen.kill());
    let ends = ends.map_err(during("open the pipes"))?;
    let _ = copy_lines(ends.log, log);
    let helper = Helper {
        session: whose.session(),
        options: options.to_vec(),
        network: network.clone(),
        log: log.clone(),
        protected: None,
    };
    let answers = answers(ends.ask, place, helper, heard).inspect_err(|_| screen.kill())?;
    let told = network.bring(News::First, &ends.show, &ends.orders);
    told.inspect_err(|_| screen.kill())?;
    // Only the network part has them now, so that it sees when this part ends.
    drop((ends.show, ends.orders));

    let mut look = Instant::now();
    let end = loop {
        let event = events.recv_timeout(LOOK);
        if matches!(event, Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected))
            || heard.stop.load(Ordering::Relaxed)
        {
            break End::Stop;
        }
        let ended = network
            .part
            .ended()
            .map(|code| ended("network", code))
            .or_else(|| screen.ended().map(|code| ended(name, code)));
        if ended.is_some() || event.is_ok() || look.elapsed() > Duration::from_secs(2) {
            look = Instant::now();
            if !Whose::now().is_some_and(|now| now.is(whose)) {
                break End::Changed;
            }
        }
        if let Some(why) = ended {
            break End::Failed(why);
        }
        if event.is_err() && heard.hangs() {
            screen.kill();
            break End::Failed(format!("the {name} part hangs"));
        }
    };

    // It brings the screens back and ends. It tells the client only if nobody else takes
    // over.
    let mut life = File::from(ends.life);
    if matches!(end, End::Changed) {
        // If this fails, it has ended already.
        let _ = life.write_all(&[1]);
    }
    drop(life);
    if screen.wait(PATIENCE).is_none() {
        log.say(&format!("the {name} part does not end by itself"));
        screen.kill();
    }
    // The display is off after this, whatever happened.
    let _ = answers.join();
    Ok(end)
}

fn ended(part: &str, code: u32) -> String {
    format!("the {part} part ended with code {code:#x}")
}

struct Network {
    part: Part,
    /// Tells it about the other parts. It ends when this is gone.
    news: Mutex<Option<PipeWriter>>,
}

impl Network {
    fn start(options: &[OsString], log: &Arc<Log>) -> io::Result<Self> {
        let (lines, errors) = io::pipe()?;
        copy_lines(lines, log)?;
        let (theirs, news) = io::pipe()?;
        // It says nothing there.
        let (_silent, output) = io::pipe()?;
        let mut options = words(["network", "--managed"], options);
        if may_ctrl_alt_del(&options) && ctrl_alt_del::is_allowed() {
            options.push("--ctrl-alt-del".into());
        }
        let part = Part::network(&options, [&theirs.into(), &output.into(), &errors.into()])
            .map_err(during("start the network part"))?;
        let news = Mutex::new(Some(news));
        Ok(Self { part, news })
    }

    fn tell(&self, news: News) -> io::Result<()> {
        let mut pipe = self.news.lock().unwrap_or_else(PoisonError::into_inner);
        let pipe = pipe.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        writeln!(pipe, "{}", news.to_line())
    }

    /// Hands over the two pipes to a part that has the screen.
    fn bring(
        &self,
        news: fn(usize, usize) -> News,
        show: &OwnedHandle,
        orders: &OwnedHandle,
    ) -> io::Result<()> {
        self.tell(news(self.part.give(show)?, self.part.give(orders)?))
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        // It says goodbye to the client.
        *self.news.get_mut().unwrap_or_else(PoisonError::into_inner) = None;
        if self.part.wait(GOODBYE).is_none() {
            self.part.kill();
        }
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
        network.bring(News::Other, &ends.show, &ends.orders)?;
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
    mut ask: File,
    place: &Place,
    mut helper: Helper,
    heard: &Arc<Heard>,
) -> io::Result<JoinHandle<()>> {
    let (place, log, heard) = (place.clone(), helper.log.clone(), heard.clone());
    // Whatever the desktop part says.
    let prompts = !helper.options.iter().any(|o| o == NO_PROMPTS);
    let may_ctrl_alt_del = may_ctrl_alt_del(&helper.options);
    thread::Builder::new().name("screen".into()).spawn(move || {
        let mut screen: Option<Powered> = None;
        let mut work = |question| {
            match question {
                Question::On(mode) => {
                    *heard.client() = Client::Now;
                    screen = None;
                    screen = Some(Powered::on(&place, mode)?);
                }
                Question::Off => {
                    heard.client_left();
                    match &mut screen {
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
                    }
                }
                Question::Only(mode) => helper.only_virtual(mode)?,
                Question::Protected if prompts => helper.protected()?,
                Question::Protected => {
                    return Err(Error::Manager("that was switched off".into()));
                }
                Question::CtrlAltDel if may_ctrl_alt_del => {
                    ctrl_alt_del::press()?;
                    log.say("pressed Ctrl+Alt+Del for the client");
                }
                Question::CtrlAltDel => {
                    return Err(Error::Manager("that was switched off".into()));
                }
                Question::Locked => heard.locked.store(true, Ordering::Relaxed),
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
        heard.client_left();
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
    fn it_remembers_when_a_client_was_there() {
        let heard = Heard::default();
        heard.client_left();
        assert!(heard.client_seen().is_none());
        *heard.client() = Client::Now;
        assert!(heard.client_seen().is_some());
        heard.client_left();
        let left = heard.client_seen();
        assert!(left.is_some());
        // Leaving twice changes nothing.
        heard.client_left();
        assert_eq!(heard.client_seen(), left);
    }

    fn heard(client: Client, locked: bool) -> Heard {
        let heard = Heard::default();
        *heard.client() = client;
        heard.locked.store(locked, Ordering::Relaxed);
        heard
    }

    #[test]
    fn whoever_signs_in_from_afar_is_remembered_until_it_is_locked() {
        let mut afar = Afar::default();
        assert!(!afar.begins(1, None));
        afar.ended(&heard(Client::Now, false));
        assert!(afar.begins(1, Some("a")));
        // It failed before it could lock anything, more than once.
        afar.ended(&heard(Client::Never, false));
        assert!(afar.begins(1, Some("a")));
        afar.ended(&heard(Client::Now, false));
        assert!(afar.begins(1, Some("a")));
        // From now on, a part that fails has nothing to do with that.
        afar.ended(&heard(Client::Now, true));
        assert!(!afar.begins(1, Some("a")));
    }

    #[test]
    fn another_user_can_sign_in_from_afar_without_the_sign_in_screen() {
        let mut afar = Afar::default();
        assert!(!afar.begins(1, Some("a")));
        afar.ended(&heard(Client::Now, false));
        assert!(afar.begins(2, Some("b")));
        afar.ended(&heard(Client::Now, true));
        assert!(afar.begins(1, Some("a")));
    }

    #[test]
    fn whoever_signs_in_at_the_computer_is_not_from_afar() {
        let mut afar = Afar::default();
        assert!(!afar.begins(1, None));
        afar.ended(&heard(Client::Never, false));
        assert!(!afar.begins(1, Some("a")));
        // The client was there long ago.
        if let Some(long_ago) = Instant::now().checked_sub(RECENTLY) {
            afar.ended(&heard(Client::Until(long_ago), false));
            assert!(!afar.begins(1, None));
            assert!(!afar.begins(2, Some("a")));
        }
    }

    #[test]
    fn it_waits_longer_each_time_but_never_long() {
        let waits: Vec<_> = (1..=8).map(|n| pause_after(n).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30, 30]);
        let all: Duration = (1..TRIES).map(pause_after).sum();
        assert!((120..300).contains(&all.as_secs()));
    }
}
