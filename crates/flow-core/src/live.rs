//! The network side of a video stream, from the client's request to its end. The pictures
//! come from the part of the host that has the screen, through [`crate::link`].

use std::{
    io,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering},
        mpsc::{RecvTimeoutError, sync_channel},
    },
    thread,
    time::Duration,
};

use flow_proto::{
    clipboard::{Copied, Text},
    control::{
        Capability, HostTimes, MAX_TEXT, MAX_TIMES, Message, Mode, Numbers, Pointer, Special,
        System,
    },
    input::Input,
    link::{Frame, Start, State, ToNetwork, ToScreen},
    video::{DEFAULT_PIECE, FrameInfo, HEADER_LEN, Packetizer, Profile},
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};

use crate::{
    bitrate::Bitrate,
    clipboard,
    connection::{Datagrams, Error, Peer, Receiver, Sender, Session},
    display::DisplayMode,
    input::{self, Arrived, Heard, Inputs},
    link::{Event, NetworkEnd, Nudge, Writer},
    picture::is_after,
    stats::Times,
};

const STREAM: u16 = 1;
/// Extra packets per 100 data packets, which replace lost ones.
const EXTRA_PERCENT: usize = 20;
/// How long a client may take to say what it wants.
const START_LIMIT: Duration = Duration::from_secs(5);
/// A client that may not stay has this long to read why.
const FAREWELL: Duration = Duration::from_millis(500);
/// Without a new frame for this long, the picture counts as still.
const STILL: Duration = Duration::from_millis(30);
/// Packets that wait this long to leave show that the bitrate is too high.
const STUCK: Duration = Duration::from_millis(50);
/// Fewer waiting bytes than this are normal.
const SMALL: usize = 16 * 1024;
/// How often the client hears how the host is doing.
const TELL: Duration = Duration::from_millis(500);
/// A client can ask for one of this many pictures, and not for fewer.
const MOST_LEFT_OUT: u16 = 8;
const NOTHING: u64 = u64::MAX;
/// How often to look whether there is room again, and otherwise whether all is well.
const BUSY: Duration = Duration::from_millis(1);
const CALM: Duration = Duration::from_millis(10);
/// How often the part with the screen hears that the client is still there.
const ALIVE: Duration = Duration::from_millis(100);

/// A client waits this long for a new part with the screen when the old one is gone. The
/// computer may be slow while somebody signs in.
const ALONE: Duration = Duration::from_secs(60);
/// How often to ask whether the client may still be here.
const CHECK: Duration = Duration::from_millis(250);
const STOPPED: &str = "the host has stopped";
/// Why there is no picture for a client.
pub const NOBODY: &str = "nobody is signed in on that computer";

/// Reads the clock that the capture uses for its times.
pub type Now = fn() -> Duration;

enum Order {
    Say(Message),
    End(String),
}

/// A client that has asked for video. Dropping it ends the connection.
pub struct Live {
    pub peer: Peer,
    /// What this side has offered to the client.
    pub offered: Vec<Capability>,
    pub mode: DisplayMode,
    datagrams: Datagrams,
    orders: mpsc::Sender<Order>,
    control: JoinHandle<()>,
    runtime: Handle,
    now: Now,
    /// The number from the client's last `Recover`, or `NOTHING`.
    asked: Arc<AtomicU64>,
    /// The client wants one of this many pictures.
    every: Arc<AtomicU16>,
    /// The most that the client wants the video to use. 0 if it does not mind.
    most: Arc<AtomicU32>,
    /// The size that the client wants now, until it was passed on.
    new_size: NewSize,
    /// What the client wants done, until it was passed on.
    specials: Specials,
    /// `None` if the client may not have the clipboard.
    copied: Option<watch::Sender<Option<Copied>>>,
    /// The newest text that the client has copied, until it was passed on.
    pasted: Pasted,
    packetizer: Packetizer,
    next: u32,
    last_key: Option<u32>,
    last_sent: Duration,
    told_still: bool,
    wants_key: bool,
    busy_since: Option<Duration>,
    bitrate: Bitrate,
    /// Of the frames that the client has not heard about.
    times: Vec<HostTimes>,
    last_told: Duration,
    inputs: Option<Inputs>,
    mouse: MouseNews,
    check: Option<Check>,
}

/// Says why the client may not stay, if that is so.
type Check = Box<dyn FnMut() -> Option<String> + Send>;

type Pasted = Arc<Mutex<Option<Text>>>;
type NewSize = Arc<Mutex<Option<Mode>>>;
/// Each at most once.
type Specials = Arc<Mutex<Vec<Special>>>;

/// The newest news of one kind. `None` until there is any.
type News<T> = Arc<watch::Sender<Option<T>>>;

/// For the client about the mouse on this computer. Only the newest news count.
struct MouseNews {
    look: News<Option<Pointer>>,
    held: News<bool>,
}

/// The first news always go out, whatever they are, and later ones if something is new.
fn put<T: PartialEq>(news: &News<T>, value: T) {
    let value = Some(value);
    news.send_if_modified(|old| {
        let new = *old != value;
        *old = value;
        new
    });
}

impl Live {
    /// Waits until the client says what it wants. `max` is the highest bitrate in bits
    /// per second. A client that asks for something impossible is told so.
    ///
    /// `nudge` wakes up whoever gets the pictures, when the client asks for something.
    pub async fn begin(
        mut session: Session,
        max: u32,
        now: Now,
        nudge: Nudge,
    ) -> Result<Self, Error> {
        if !session.peer.capabilities.contains(&Capability::HEVC) {
            session
                .refuse("this host sends HEVC, which the client cannot show")
                .await;
            return Err(Error::Protocol("a client without HEVC"));
        }
        let mut most = 0;
        let start = async {
            loop {
                match session.receiver.next().await? {
                    Message::Start { mode } => return Ok(mode),
                    Message::Limit { bits } => most = bits,
                    Message::Ping { sent } => pong(&mut session.sender, sent, now).await?,
                    _ => {}
                }
            }
        };
        let wanted = timeout(START_LIMIT, start)
            .await
            .unwrap_or(Err(Error::TimedOut))?;
        let mode = match DisplayMode::try_from(wanted) {
            Ok(mode) => mode,
            Err(why) => {
                session.refuse(&why.to_string()).await;
                return Err(Error::Protocol("display mode"));
            }
        };
        let Session {
            peer,
            offered,
            sender,
            receiver,
            datagrams,
        } = session;
        let asked = Arc::new(AtomicU64::new(NOTHING));
        let every = Arc::new(AtomicU16::new(1));
        let bitrate = Bitrate::new(max, most, now());
        let most = Arc::new(AtomicU32::new(most));
        let new_size = NewSize::default();
        let specials = Specials::default();
        // Who may not use the keys may not do this either.
        let controls = [&offered, &peer.capabilities]
            .iter()
            .all(|side| side.contains(&Capability::INPUT));
        let allowed = if controls {
            offered.clone()
        } else {
            Vec::new()
        };
        let pasted = Pasted::default();
        let copies = [&offered, &peer.capabilities]
            .iter()
            .all(|side| side.contains(&Capability::CLIPBOARD));
        // Others can open the stream too, but nobody ever reads it.
        let copied = copies.then(|| {
            let (copied, news) = watch::channel(None);
            let (datagrams, pasted, nudge) = (datagrams.clone(), pasted.clone(), nudge.clone());
            tokio::spawn(async move {
                let paste = |text| {
                    *lock(&pasted) = Some(text);
                    nudge.wake();
                };
                if clipboard::serve(&datagrams, news, paste).await.is_err() {
                    datagrams.close();
                }
            });
            copied
        });
        let (orders, inbox) = mpsc::channel(8);
        let (look, looks) = watch::channel(None);
        let (held, holds) = watch::channel(None);
        let mouse = MouseNews {
            look: Arc::new(look),
            held: Arc::new(held),
        };
        let heard = Heard::default();
        heard.set(now());
        // What others send all the same is never read.
        let inputs = controls.then(|| {
            let (sender, arrived) = sync_channel(input::MAX_WAITING);
            let receive = input::receive(datagrams.clone(), sender, heard.clone(), now);
            let datagrams = datagrams.clone();
            tokio::spawn(async move {
                // Whatever ends it, a session whose keys do not work has to end too.
                receive.await;
                datagrams.close();
            });
            Inputs {
                arrived,
                heard: heard.clone(),
                now,
            }
        });
        let control = control(
            sender,
            receiver,
            datagrams.clone(),
            inbox,
            (looks, holds),
            Told {
                asked: asked.clone(),
                every: every.clone(),
                most: most.clone(),
                new_size: new_size.clone(),
                specials: specials.clone(),
                allowed,
                heard,
                nudge,
            },
            now,
        );
        Ok(Self {
            peer,
            offered,
            mode,
            datagrams,
            orders,
            control: tokio::spawn(control),
            runtime: Handle::current(),
            now,
            asked,
            every,
            most,
            new_size,
            specials,
            copied,
            pasted,
            packetizer: Packetizer::default(),
            next: 0,
            last_key: None,
            last_sent: now(),
            told_still: true,
            wants_key: false,
            busy_since: None,
            bitrate,
            times: Vec::new(),
            last_told: now(),
            inputs,
            mouse,
            check: None,
        })
    }

    /// Asks `check` now and then during the session, which ends when that gives a reason.
    pub fn ends_if(&mut self, check: impl FnMut() -> Option<String> + Send + 'static) {
        self.check = Some(Box::new(check));
    }

    /// Why the client is gone, if it is.
    pub fn end_reason(&self) -> Option<Error> {
        self.datagrams.end_reason()
    }

    /// Tells the client what people call this computer, and what runs on it.
    pub fn introduce(&self, name: &str, system: &System) {
        let short = |text: &str| {
            let mut text = text.to_owned();
            while text.len() > MAX_TEXT {
                text.pop();
            }
            text
        };
        self.say(Message::About { name: short(name) });
        self.say(Message::System(System {
            kind: system.kind,
            name: short(&system.name),
        }));
    }

    /// Tells the client now and then how this side is doing.
    fn tell(&mut self, now: Duration) {
        if now.saturating_sub(self.last_told) < TELL {
            return;
        }
        self.last_told = now;
        let (sent, lost) = self.datagrams.packets();
        let frames = std::mem::take(&mut self.times);
        self.say(Message::Numbers(Numbers {
            stream: STREAM,
            limit: self.bitrate.current(),
            sent,
            lost,
            frames,
        }));
    }

    /// Tells the client why this ends, and waits a moment until it has read that. Not
    /// for use in async code.
    fn end(mut self, reason: &str) {
        if self.orders.try_send(Order::End(reason.to_owned())).is_ok() {
            let limit = Duration::from_secs(2);
            let _ = self
                .runtime
                .block_on(async { timeout(limit, &mut self.control).await });
        }
    }

    fn say(&self, message: Message) {
        // This fails if the client is gone, or if it has not read anything for so long
        // that the messages pile up.
        let _ = self.orders.try_send(Order::Say(message));
    }

    /// Whether the last frames are still waiting to leave this computer.
    fn is_busy(&mut self, now: Duration) -> bool {
        let frame = self.bitrate.current() / 8 / self.mode.refresh_hz();
        let busy = self.datagrams.unsent() > SMALL.max(frame as usize);
        self.busy_since = busy.then(|| self.busy_since.unwrap_or(now));
        busy
    }

    fn new_bitrate(&mut self, now: Duration) -> Option<u32> {
        let stuck = self
            .busy_since
            .is_some_and(|since| now.saturating_sub(since) > STUCK);
        self.bitrate.limit(self.most.load(Ordering::Relaxed));
        self.bitrate.step(now, self.datagrams.path(), stuck)
    }

    /// Whether the client needs a keyframe that is not on its way yet.
    fn needs_key(&mut self) -> bool {
        let asked = self.asked.swap(NOTHING, Ordering::Relaxed);
        if let Ok(number) = u32::try_from(asked) {
            self.wants_key |= self.last_key.is_none_or(|key| !is_after(key, number));
        }
        self.wants_key
    }

    fn send(&mut self, frame: &Frame, data: &[u8]) -> Result<(), Error> {
        let info = FrameInfo {
            stream: STREAM,
            number: self.next,
            keyframe: frame.key,
            profile: Profile::Game,
            captured: micros(frame.shown),
        };
        // An even number, as the error correction needs.
        let piece = self.datagrams.max_len().saturating_sub(HEADER_LEN) & !1;
        let packets = self
            .packetizer
            .split(&info, data, piece.min(DEFAULT_PIECE), EXTRA_PERCENT)
            .map_err(|_| Error::Protocol("own frame"))?;
        for packet in packets {
            self.datagrams.send(packet)?;
        }
        self.bitrate.sent(data.len());
        if frame.key {
            self.last_key = Some(self.next);
            self.wants_key = false;
        }
        self.next = self.next.wrapping_add(1);
        self.last_sent = (self.now)();
        self.told_still = false;
        Ok(())
    }

    /// Sends a frame that has just arrived from the part with the screen.
    fn frame(&mut self, frame: &Frame, data: &[u8], report: &mut Report) -> Result<(), Error> {
        let arrived = (self.now)();
        let between = |from: Duration, to: Duration| to.saturating_sub(from);
        if self.times.len() < MAX_TIMES {
            let part = |from, to| u32::try_from(between(from, to).as_micros()).unwrap_or(u32::MAX);
            self.times.push(HostTimes {
                number: self.next,
                capture: part(frame.shown, frame.ready),
                encode: part(frame.ready, arrived),
            });
        }
        self.send(frame, data)?;
        let sent = (self.now)();
        report.frames += 1;
        report.keyframes += u64::from(frame.key);
        report.bytes += data.len() as u64;
        if !frame.again {
            if let Some(time) = frame.capture {
                report.capture.add(time);
            }
            report.wait.add(between(frame.ready, frame.start));
        }
        report.copy.add(frame.copy);
        report.encode.add(frame.encode);
        report.hand_over.add(between(frame.done, arrived));
        report.send.add(between(arrived, sent));
        report.total.add(between(frame.shown, sent));
        Ok(())
    }

    /// Gets a picture from the part with the screen, and passes everything on in both
    /// directions until that part ends the session. It calls the client `name`.
    ///
    /// Returns why the session has ended. An error means that the host stops.
    pub fn relay(mut self, end: &NetworkEnd, name: &str) -> io::Result<(Ended, Report)> {
        let now = self.now;
        let mode = |v: u32| v as u16;
        let mut mode = Mode {
            width: mode(self.mode.width()),
            height: mode(self.mode.height()),
            refresh_hz: mode(self.mode.refresh_hz()),
        };
        let mut report = Report::default();
        // Has the screen instead, while it is there.
        let mut other: Option<(u32, Side)> = None;
        // The last news from the first part, for when it has the screen again.
        let (mut look, mut held) = (None, false);
        // Its pictures cannot be used before a keyframe.
        let mut stale = false;
        let mut covered = false;
        // What the client has copied last, for a new first part. Somebody may just sign in.
        let mut copied: Option<Text> = None;
        let mut bits = self.bitrate.current();
        report.lowest = bits;
        let mut start = Start {
            mode,
            bits,
            input: self.inputs.is_some(),
            sound: self.peer.capabilities.contains(&Capability::SOUND),
            clipboard: self.copied.is_some(),
            name: name.to_owned(),
        };
        let mut screen = None;
        if let Some((_, writer)) = &*end.first.borrow() {
            let told = writer.to_screen(&ToScreen::Start(start.clone()));
            if !end.is_changing() {
                told?;
            }
            // If it is gone, we hear that soon.
            screen = Some(Side::new(writer.clone(), bits));
        }
        // Since when there is no first part.
        let mut alone = screen.is_none().then(now);
        self.say(started(mode));
        // It may have come just before that was known. Nobody says it again.
        if screen.is_none() && end.nobody().load(Ordering::Relaxed) {
            self.end(NOBODY);
            return Ok((Ended::Here(NOBODY.into()), report));
        }
        let route = Route(Arc::new(Mutex::new(Some(writer_of(&screen)))));
        let hands = self.inputs.take().map(|inputs| {
            let route = route.clone();
            let run = move || forward(&inputs, &route);
            thread::Builder::new().name("input".into()).spawn(run)
        });
        let hands = hands.transpose()?;
        let mut gone = None;
        let mut busy = false;
        let mut check = self.check.take();
        let mut checked = None;
        // Since when the client may not be here any more.
        let mut ended: Option<Duration> = None;
        let reason = loop {
            let wait = if busy { BUSY } else { CALM };
            let mut left = false;
            match end.inbox.recv_timeout(wait) {
                Ok(Event::Message(id, message)) => {
                    let Some(side) = screen.as_mut().filter(|_| end.is_first(id)) else {
                        continue;
                    };
                    match message {
                        ToNetwork::Frame(frame, data) => {
                            side.state.taken = side.state.taken.wrapping_add(1);
                            if gone.is_none()
                                && ended.is_none()
                                && other.is_none()
                                && (frame.key || !stale)
                            {
                                stale = false;
                                report.skipped = frame.skipped;
                                report.left_out = frame.left_out;
                                self.show(&frame, &data, &mut report);
                            }
                        }
                        ToNetwork::Sound(packet) if ended.is_none() => {
                            drop(self.datagrams.send(packet));
                        }
                        ToNetwork::Sound(_) => {}
                        ToNetwork::Look(new) => {
                            if other.is_none() {
                                put(&self.mouse.look, new.clone());
                            }
                            look = Some(new);
                        }
                        ToNetwork::Held(new) => {
                            if other.is_none() {
                                put(&self.mouse.held, new);
                            }
                            held = new;
                        }
                        ToNetwork::Showing(new) => {
                            self.shows(new, &mut mode);
                        }
                        ToNetwork::Covered(cover) => {
                            covered = cover.is_some();
                            self.say(Message::Covered(cover));
                        }
                        ToNetwork::Copied(new) => {
                            copied = None;
                            // Not what programs copy while somebody types a password.
                            if let Some(news) = &self.copied
                                && ended.is_none()
                                && other.is_none()
                            {
                                news.send_replace(Some(new));
                            }
                        }
                        ToNetwork::End(reason) => break reason,
                    }
                }
                Ok(Event::First(id, writer)) => {
                    let came = end.has_come(id, writer.clone());
                    if gone.is_some() {
                        // The one that had to let go of this client is not there any more.
                        break String::new();
                    }
                    start.bits = self.bitrate.current();
                    start.sound = self.peer.capabilities.contains(&Capability::SOUND);
                    if came && writer.to_screen(&ToScreen::Start(start.clone())).is_ok() {
                        screen = Some(Side::new(writer.clone(), start.bits));
                        alone = None;
                        if let Some(text) = copied.clone() {
                            // If this fails, we hear soon that it is gone.
                            let _ = writer.to_screen(&ToScreen::Paste(text));
                        }
                        self.shows(start.mode, &mut mode);
                    } else {
                        screen = None;
                        alone = alone.or_else(|| Some(now()));
                    }
                    if std::mem::take(&mut covered) {
                        self.say(Message::Covered(None));
                    }
                    (look, held) = (None, false);
                    if other.is_none() {
                        route.lead_to(writer_of(&screen));
                        put(&self.mouse.held, false);
                        (stale, self.wants_key) = (true, true);
                    }
                }
                Ok(Event::Closed(id)) => {
                    if end.has_left(id) {
                        if !end.is_changing() {
                            self.end(STOPPED);
                            return Err(io::ErrorKind::BrokenPipe.into());
                        }
                        if gone.is_some() {
                            break String::new();
                        }
                        screen = None;
                        alone = Some(now());
                        held = false;
                        if other.is_none() {
                            route.lead_to(Writer::closed());
                            put(&self.mouse.held, false);
                        }
                    }
                }
                Ok(Event::Nobody) => break NOBODY.into(),
                Ok(Event::Other(id, writer)) if gone.is_none() => {
                    start.bits = self.bitrate.current();
                    // It always comes from the first part.
                    start.sound = false;
                    let clipboard = false;
                    // The screen has this size, whatever the client would like.
                    let start = Start {
                        mode,
                        clipboard,
                        ..start.clone()
                    };
                    let bits = start.bits;
                    if writer.to_screen(&ToScreen::Start(start)).is_ok() {
                        route.lead_to(writer.clone());
                        let new = Side::new(writer, bits);
                        if let Some((_, old)) = other.replace((id, new)) {
                            old.writer.close();
                        }
                        put(&self.mouse.held, false);
                    }
                }
                // Dropping it turns it away.
                Ok(Event::Other(..)) => {}
                Ok(Event::FromOther(id, message)) => {
                    if let Some((_, side)) = other.as_mut().filter(|(now, _)| *now == id) {
                        match message {
                            ToNetwork::Frame(frame, data) => {
                                side.state.taken = side.state.taken.wrapping_add(1);
                                if gone.is_none() && ended.is_none() {
                                    self.show(&frame, &data, &mut report);
                                }
                            }
                            ToNetwork::Look(look) => put(&self.mouse.look, look),
                            ToNetwork::Held(held) => put(&self.mouse.held, held),
                            ToNetwork::Sound(_)
                            | ToNetwork::Showing(_)
                            | ToNetwork::Covered(_)
                            | ToNetwork::Copied(_) => {}
                            ToNetwork::End(_) => left = true,
                        }
                    }
                }
                Ok(Event::OtherLeft(id)) => left = matches!(other, Some((now, _)) if now == id),
                Ok(Event::Nudge) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    self.end(STOPPED);
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
            }
            if gone.is_some() {
                continue;
            }
            let time = now();
            if checked.is_none_or(|last| time.saturating_sub(last) >= CHECK) {
                checked = Some(time);
                if let Some(reason) = check.as_mut().and_then(|check| check()) {
                    check = None;
                    ended = Some(time);
                    // From here on, nothing of the client gets through, whatever it does.
                    route.shut();
                    let _ = self.orders.try_send(Order::End(reason));
                }
            }
            if ended.is_some() {
                lock(&self.specials).clear();
                lock(&self.new_size).take();
                lock(&self.pasted).take();
            }
            if ended.is_some_and(|since| time.saturating_sub(since) > FAREWELL) {
                self.datagrams.close();
            }
            // After an error, this knows more.
            let end_reason = self.end_reason();
            if (left || end_reason.is_some())
                && let Some((_, side)) = other.take()
            {
                route.lead_to(writer_of(&screen));
                side.writer.close();
                (stale, self.wants_key) = (true, true);
                if let Some(look) = &look {
                    put(&self.mouse.look, look.clone());
                }
                put(&self.mouse.held, held);
            }
            // The first part does it, whoever has the screen. If that is not there, nobody
            // does it later, when the client does not expect it any more. This comes before the
            // end: some lock the computer and leave at once.
            let specials = std::mem::take(&mut *lock(&self.specials));
            if let Some(side) = &screen {
                for special in specials {
                    let told = side.writer.to_screen(&ToScreen::Special(special));
                    if !end.is_changing() {
                        told?;
                    }
                }
            }
            if let Some(reason) = end_reason {
                let told = screen
                    .as_ref()
                    .map(|side| side.writer.to_screen(&ToScreen::Gone(reason.to_string())));
                gone = Some(reason);
                match told {
                    Some(Err(e)) if !end.is_changing() => return Err(e),
                    Some(_) => continue,
                    None => break String::new(),
                }
            }
            if alone.is_some_and(|since| time.saturating_sub(since) > ALONE) {
                break "nothing shows the screen of that computer any more".into();
            }
            // It waits while Windows asks for something, and until somebody has signed in.
            if other.is_none()
                && let Some(side) = &screen
                && let Some(text) = lock(&self.pasted).take()
            {
                let told = side.writer.to_screen(&ToScreen::Paste(text.clone()));
                if !end.is_changing() {
                    told?;
                }
                copied = Some(text);
            }
            // Not while another part has the screen, which would lose it.
            let new_size = other.is_none().then(|| lock(&self.new_size).take());
            if let Some(wanted) = new_size.flatten() {
                // A new first part starts with it.
                start.mode = wanted;
                if let Some(side) = &screen {
                    let told = side.writer.to_screen(&ToScreen::Resize(wanted));
                    if !end.is_changing() {
                        told?;
                    }
                }
            }
            busy = self.is_busy(time);
            bits = self.new_bitrate(time).unwrap_or(bits);
            let new = State {
                taken: 0,
                busy,
                bits,
                every: self.every.load(Ordering::Relaxed),
                key: self.needs_key(),
            };
            report.lowest = report.lowest.min(bits);
            report.last = bits;
            let first = if let Some((_, side)) = &mut other {
                // If this fails, it is about to leave.
                let _ = side.tell(new);
                State {
                    busy: true,
                    key: false,
                    ..new
                }
            } else {
                new
            };
            if let Some(side) = &mut screen {
                let told = side.tell(first);
                if !end.is_changing() {
                    told?;
                }
            }
            self.tell(time);
            if !busy {
                self.is_still(time);
            }
        };
        if let Some((_, side)) = other {
            side.writer.close();
        }
        self.end(&reason);
        if let Some(hands) = hands {
            // Nothing of this client may arrive after the start of the next one.
            let _ = hands.join();
        }
        Ok((gone.map_or(Ended::Here(reason), Ended::Gone), report))
    }

    /// Tells the client if the pictures get another size than the `old` one.
    fn shows(&mut self, new: Mode, old: &mut Mode) {
        if new != *old
            && let Ok(valid) = DisplayMode::try_from(new)
        {
            (*old, self.mode) = (new, valid);
            self.say(started(new));
        }
    }

    /// Sends a picture, or ends the connection if that is not possible.
    fn show(&mut self, frame: &Frame, data: &[u8], report: &mut Report) {
        if self.frame(frame, data, report).is_err() && self.end_reason().is_none() {
            self.datagrams.close();
        }
    }

    /// Tells the client once when the picture has stopped changing.
    fn is_still(&mut self, now: Duration) {
        if !self.told_still && now.saturating_sub(self.last_sent) >= STILL {
            self.told_still = true;
            self.say(Message::Newest {
                stream: STREAM,
                number: self.next.wrapping_sub(1),
            });
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.datagrams.close();
    }
}

fn started(mode: Mode) -> Message {
    Message::Started {
        stream: STREAM,
        codec: Capability::HEVC,
        mode,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn micros(time: Duration) -> u64 {
    time.as_micros() as u64
}

async fn pong(sender: &mut Sender, sent: u64, now: Now) -> Result<(), Error> {
    let time = micros(now());
    let pong = Message::Pong {
        sent,
        received: time,
        replied: time,
    };
    sender.send(&pong).await
}

type Mouse = (
    watch::Receiver<Option<Option<Pointer>>>,
    watch::Receiver<Option<bool>>,
);

/// What the control messages say, for the other parts.
struct Told {
    asked: Arc<AtomicU64>,
    every: Arc<AtomicU16>,
    most: Arc<AtomicU32>,
    new_size: NewSize,
    specials: Specials,
    /// What the client may ask for.
    allowed: Vec<Capability>,
    heard: Heard,
    nudge: Nudge,
}

/// Reads and writes the control messages while the video runs.
async fn control(
    mut sender: Sender,
    mut receiver: Receiver,
    datagrams: Datagrams,
    mut orders: mpsc::Receiver<Order>,
    (mut looks, mut holds): Mouse,
    told: Told,
    now: Now,
) {
    loop {
        let done = tokio::select! {
            message = receiver.next() => match message {
                Ok(Message::Ping { sent }) => {
                    told.heard.set(now());
                    pong(&mut sender, sent, now).await
                }
                Ok(Message::Recover { stream: STREAM, number }) => {
                    told.asked.store(number.into(), Ordering::Relaxed);
                    told.nudge.wake();
                    Ok(())
                }
                Ok(Message::Rate { stream: STREAM, every: wanted }) => {
                    let wanted = wanted.clamp(1, MOST_LEFT_OUT);
                    told.every.store(wanted, Ordering::Relaxed);
                    told.nudge.wake();
                    sender.send(&Message::Rate { stream: STREAM, every: wanted }).await
                }
                Ok(Message::Limit { bits }) => {
                    told.most.store(bits, Ordering::Relaxed);
                    told.nudge.wake();
                    Ok(())
                }
                Ok(Message::Resize { mode }) => {
                    // An impossible size changes nothing.
                    if DisplayMode::try_from(mode).is_ok() {
                        *lock(&told.new_size) = Some(mode);
                        told.nudge.wake();
                    }
                    Ok(())
                }
                Ok(Message::Special(special)) => {
                    if told.allowed.contains(&special.needs()) {
                        let mut all = lock(&told.specials);
                        if !all.contains(&special) {
                            all.push(special);
                        }
                        drop(all);
                        told.nudge.wake();
                    }
                    Ok(())
                }
                Ok(_) => Ok(()),
                Err(error) => Err(error),
            },
            Ok(()) = looks.changed() => {
                let look = looks.borrow_and_update().clone();
                match look {
                    Some(look) => sender.send(&Message::Pointer(look)).await,
                    None => Ok(()),
                }
            }
            Ok(()) = holds.changed() => {
                let held = *holds.borrow_and_update();
                match held {
                    Some(held) => sender.send(&Message::Held(held)).await,
                    None => Ok(()),
                }
            }
            order = orders.recv() => match order {
                Some(Order::Say(message)) => sender.send(&message).await,
                Some(Order::End(reason)) => {
                    sender.refuse(&reason, &datagrams).await;
                    return;
                }
                None => return,
            },
        };
        if done.is_err() {
            datagrams.close();
            return;
        }
    }
}

/// One part with the screen, and what it knows about the network.
struct Side {
    writer: Writer,
    state: State,
    /// How many frames it knows to be taken.
    told: u32,
}

impl Side {
    fn new(writer: Writer, bits: u32) -> Self {
        let state = State {
            taken: 0,
            bits,
            every: 1,
            key: false,
            busy: false,
        };
        Self {
            writer,
            state,
            told: 0,
        }
    }

    /// Says everything new, except for the number of taken frames, which is counted here.
    fn tell(&mut self, new: State) -> io::Result<()> {
        let taken = self.state.taken;
        let new = State { taken, ..new };
        // Also when only `taken` is new, which allows the next frame.
        if new != self.state || self.told != taken {
            self.writer.to_screen(&ToScreen::State(new))?;
            self.told = taken;
            self.state = new;
        }
        Ok(())
    }
}

fn writer_of(side: &Option<Side>) -> Writer {
    side.as_ref()
        .map_or_else(Writer::closed, |side| side.writer.clone())
}

/// Leads to the part that gets the mouse and keyboard.
#[derive(Clone)]
struct Route(Arc<Mutex<Option<Writer>>>);

impl Route {
    /// Nothing stays held in the part that had them before.
    fn lead_to(&self, writer: Writer) {
        if let Some(to) = &mut *lock(&self.0) {
            let _ = to.to_screen(&ToScreen::Input(Input::ReleaseAll));
            *to = writer;
        }
    }

    /// Nothing stays held, and nothing gets through any more.
    fn shut(&self) {
        if let Some(to) = lock(&self.0).take() {
            let _ = to.to_screen(&ToScreen::Input(Input::ReleaseAll));
        }
    }

    /// If this fails, that part is gone, and whoever watches it knows what to do.
    fn send(&self, message: &ToScreen) {
        if let Some(to) = &*lock(&self.0) {
            let _ = to.to_screen(message);
        }
    }
}

/// Passes on what the client does with its mouse and keyboard, until the session ends.
fn forward(inputs: &Inputs, route: &Route) {
    let mut last = Duration::ZERO;
    loop {
        let message = match inputs.arrived.recv_timeout(ALIVE) {
            Ok(Arrived::Input(input)) => Some(ToScreen::Input(input)),
            Ok(Arrived::Motion(motion)) => Some(ToScreen::Motion(motion)),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let heard = inputs.heard.get();
        if heard.saturating_sub(last) >= ALIVE {
            last = heard;
            route.send(&ToScreen::Heard(heard));
        }
        if let Some(message) = message {
            route.send(&message);
        }
    }
}

/// Why a session is over.
#[derive(Debug)]
pub enum Ended {
    /// The client left, or its connection broke.
    Gone(Error),
    /// The part with the screen ended it, and says why.
    Here(String),
}

/// What happened during a stream.
#[derive(Default)]
pub struct Report {
    pub frames: u64,
    pub keyframes: u64,
    /// Not sent because the network was busy and a newer one came.
    pub skipped: u64,
    /// Not sent because the client cannot show that many.
    pub left_out: u64,
    pub bytes: u64,
    /// The lowest and the last bitrate, in bits per second.
    pub lowest: u32,
    pub last: u32,
    /// From being shown until we were told, for screens that tell when that was.
    pub capture: Times,
    /// From being captured until we started to encode it.
    pub wait: Times,
    pub copy: Times,
    pub encode: Times,
    /// From the part with the screen to the network part.
    pub hand_over: Times,
    /// Cutting it into packets and handing them to the network.
    pub send: Times,
    /// From being shown or captured, whichever was first, until it was handed to the
    /// network.
    pub total: Times,
}
