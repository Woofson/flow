//! The connection between the two parts of a host: the one that talks to the network, and
//! the one that has the screen. They are two programs with two pipes between them.
//!
//! Frames are never queued here. The part with the screen makes the next one only after
//! the network part has said that it took the last one, and that there is room.
//!
//! On Windows, a second part with the screen can take over for a while, because an ordinary
//! program cannot see prompts for permission and the lock screen. There, the first part is
//! also replaced when somebody signs in or out, and the client stays connected.

use std::{
    cell::{Cell, RefCell},
    io::{self, Read, Write},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::Duration,
};

use flow_proto::{
    clipboard::{Copied, Text},
    control::{Cover, Mode, Pointer, Special},
    input::Input,
    link::{
        Frame, HEADER_LEN, MAX_TO_NETWORK, MAX_TO_SCREEN, Start, State, ToNetwork, ToScreen, header,
    },
};

use crate::{
    clipboard::Common,
    display::DisplayMode,
    input::{self, Arrived, Heard, Inputs},
    live::Now,
    sound::{self, SoundSender},
};

/// Messages that wait for the network part. It never does anything else that takes long.
const WAITING: usize = 64;

/// The end into which one part writes. Whole messages, from any thread.
#[derive(Clone)]
pub(crate) struct Writer(Arc<Mutex<Option<Box<dyn Write + Send>>>>);

impl Writer {
    fn new(output: impl Write + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(output)))))
    }

    /// Leads nowhere.
    pub fn closed() -> Self {
        Self(Arc::default())
    }

    /// Fails if the other part is gone, or if this end was closed.
    fn write(&self, parts: &[&[u8]]) -> io::Result<()> {
        let mut output = lock(&self.0);
        let Some(open) = output.as_mut() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        let result = parts
            .iter()
            .try_for_each(|part| open.write_all(part))
            .and_then(|()| open.flush());
        if result.is_err() {
            // Half a message may be out, and nothing can follow that.
            *output = None;
        }
        result
    }

    pub fn close(&self) {
        *lock(&self.0) = None;
    }

    pub fn to_screen(&self, message: &ToScreen) -> io::Result<()> {
        self.write(&[&message.to_bytes().map_err(io::Error::other)?])
    }

    fn to_network(&self, message: &ToNetwork) -> io::Result<()> {
        self.write(&[&message.to_bytes().map_err(io::Error::other)?])
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads the next message. Ends when the other part does, or says something wrong.
fn read<T>(
    input: &mut impl Read,
    max: usize,
    parse: impl FnOnce(u8, Vec<u8>) -> Result<T, flow_proto::Error>,
) -> io::Result<T> {
    let mut head = [0; HEADER_LEN];
    input.read_exact(&mut head)?;
    let (kind, len) = header(head, max).map_err(io::Error::other)?;
    let mut body = vec![0; len];
    input.read_exact(&mut body)?;
    parse(kind, body).map_err(io::Error::other)
}

/// What wakes up the network part.
pub(crate) enum Event {
    /// From the first part. The number tells it from the ones before it.
    Message(u32, ToNetwork),
    /// There is something new to look at.
    Nudge,
    /// The first part is gone.
    Closed(u32),
    /// There is a new first part, which takes the place of the old one.
    First(u32, Writer),
    /// There will be no first part for now.
    Nobody,
    /// The host stops.
    Stop,
    /// Another part has the screen until it leaves. The number tells it from others.
    Other(u32, Writer),
    FromOther(u32, ToNetwork),
    OtherLeft(u32),
}

/// Brings other parts to the network part.
#[derive(Clone)]
pub struct Others {
    events: SyncSender<Event>,
    count: Arc<AtomicU32>,
    nobody: Arc<AtomicBool>,
}

impl Others {
    /// Brings a new first part, for a network part that is [`NetworkEnd::changing`]. It
    /// gets the client that is there now.
    pub fn first(
        &self,
        input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
    ) -> io::Result<()> {
        self.nobody.store(false, Ordering::Relaxed);
        let id = self.count.fetch_add(1, Ordering::Relaxed);
        listen(id, input, Some(Writer::new(output)), self.events.clone())
    }

    /// There will be no first part until the next one comes. Clients hear that nobody is
    /// signed in.
    pub fn nobody(&self) {
        self.nobody.store(true, Ordering::Relaxed);
        let _ = self.events.send(Event::Nobody);
    }

    /// Ends the network part.
    pub fn stop(&self) {
        let _ = self.events.send(Event::Stop);
    }

    /// Brings a part that has the screen for a while. It gets the client that is there now, and the first part gets that back when this
    /// one leaves. Without a client, it is turned away: its pipes are closed.
    pub fn add(
        &self,
        mut input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
    ) -> io::Result<()> {
        let id = self.count.fetch_add(1, Ordering::Relaxed);
        let events = self.events.clone();
        let writer = Writer::new(output);
        thread::Builder::new().name("other".into()).spawn(move || {
            if events.send(Event::Other(id, writer)).is_err() {
                return;
            }
            while let Ok(message) = read(&mut input, MAX_TO_NETWORK, ToNetwork::parse) {
                if events.send(Event::FromOther(id, message)).is_err() {
                    return;
                }
            }
            let _ = events.send(Event::OtherLeft(id));
        })?;
        Ok(())
    }
}

/// Reads what a first part says, in a thread of its own.
fn listen(
    id: u32,
    mut input: impl Read + Send + 'static,
    new: Option<Writer>,
    events: SyncSender<Event>,
) -> io::Result<()> {
    thread::Builder::new().name("link".into()).spawn(move || {
        if let Some(writer) = new
            && events.send(Event::First(id, writer)).is_err()
        {
            return;
        }
        while let Ok(message) = read(&mut input, MAX_TO_NETWORK, ToNetwork::parse) {
            if events.send(Event::Message(id, message)).is_err() {
                return;
            }
        }
        let _ = events.send(Event::Closed(id));
    })?;
    Ok(())
}

/// Wakes up the network part.
#[derive(Clone)]
pub struct Nudge(SyncSender<Event>);

impl Nudge {
    pub(crate) fn wake(&self) {
        // If there is no room, enough is there to wake it.
        let _ = self.0.try_send(Event::Nudge);
    }
}

/// Belongs to the network part, and leads to the one with the screen.
pub struct NetworkEnd {
    /// `None` while there is none.
    pub(crate) first: RefCell<Option<(u32, Writer)>>,
    /// The first part may leave, and a new one may come.
    changing: bool,
    pub(crate) inbox: Receiver<Event>,
    others: Others,
}

impl NetworkEnd {
    pub fn new(
        input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
    ) -> io::Result<Self> {
        let mut end = Self::changing();
        end.changing = false;
        let id = end.others.count.fetch_add(1, Ordering::Relaxed);
        listen(id, input, None, end.others.events.clone())?;
        *end.first.get_mut() = Some((id, Writer::new(output)));
        Ok(end)
    }

    /// Has no first part yet. They come and go through [`Self::others`], until that says
    /// that the host stops.
    pub fn changing() -> Self {
        let (events, inbox) = sync_channel(WAITING);
        Self {
            first: RefCell::default(),
            changing: true,
            inbox,
            others: Others {
                events,
                count: Arc::default(),
                nobody: Arc::default(),
            },
        }
    }

    pub fn is_changing(&self) -> bool {
        self.changing
    }

    pub fn nudge(&self) -> Nudge {
        Nudge(self.others.events.clone())
    }

    pub fn others(&self) -> Others {
        self.others.clone()
    }

    /// Whether to tell clients that nobody is signed in.
    pub fn nobody(&self) -> Arc<AtomicBool> {
        self.others.nobody.clone()
    }

    /// Says that this part listens for clients. Those that come later hear it at once.
    pub fn ready(&self) -> io::Result<()> {
        self.tell(&ToScreen::Ready)
    }

    /// Says why this part cannot go on.
    pub fn failed(&self, why: &str) -> io::Result<()> {
        self.tell(&ToScreen::Failed(why.to_owned()))
    }

    fn tell(&self, message: &ToScreen) -> io::Result<()> {
        match &*self.first.borrow() {
            Some((_, writer)) => writer.to_screen(message),
            None => Ok(()),
        }
    }

    /// Returns false if it is gone already.
    pub(crate) fn has_come(&self, id: u32, writer: Writer) -> bool {
        let fine = writer.to_screen(&ToScreen::Ready).is_ok();
        if let Some((_, old)) = self.first.replace(fine.then_some((id, writer))) {
            old.close();
        }
        fine
    }

    pub(crate) fn is_first(&self, id: u32) -> bool {
        matches!(&*self.first.borrow(), Some((now, _)) if *now == id)
    }

    /// Returns false if that was not the first part, but one before it.
    pub(crate) fn has_left(&self, id: u32) -> bool {
        self.first
            .borrow_mut()
            .take_if(|(now, _)| *now == id)
            .is_some()
    }

    /// Whether this ends. Only for the time between two clients: what the part with the
    /// screen says then is about nobody, and is thrown away.
    pub fn is_closed(&self) -> bool {
        loop {
            match self.inbox.try_recv() {
                Ok(Event::Closed(id)) => {
                    if self.has_left(id) && !self.changing {
                        return true;
                    }
                }
                Ok(Event::First(id, writer)) => drop(self.has_come(id, writer)),
                Ok(Event::Stop) | Err(mpsc::TryRecvError::Disconnected) => return true,
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => return false,
            }
        }
    }
}

/// Belongs to the part with the screen, and leads to the network part. Dropping it ends
/// that one.
pub struct ScreenEnd {
    writer: Writer,
    news: Receiver<Result<Option<Show>, String>>,
}

impl ScreenEnd {
    pub fn new(
        mut input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
        now: Now,
    ) -> io::Result<Self> {
        let writer = Writer::new(output);
        let (send, news) = mpsc::channel();
        let theirs = writer.clone();
        thread::Builder::new().name("link".into()).spawn(move || {
            let mut client = None;
            let end = loop {
                match read(&mut input, MAX_TO_SCREEN, |kind, body| {
                    ToScreen::parse(kind, &body)
                }) {
                    Ok(message) => {
                        if let Err(end) = arrived(message, &mut client, &theirs, &send, now) {
                            break end;
                        }
                    }
                    Err(_) => break GONE.to_owned(),
                }
            };
            if let Some(Client { state, .. }) = client {
                lock(&state).gone.get_or_insert_with(|| end.clone());
            }
            let _ = send.send(Err(end));
        })?;
        Ok(Self { writer, news })
    }

    /// Waits until the network part listens for clients. The error says why it cannot.
    pub fn ready(&self) -> Result<(), String> {
        self.news.recv().unwrap_or_else(|_| Err(GONE.into()))?;
        Ok(())
    }

    /// The next client that wants a picture, if one comes in this time. An error says why
    /// there will be none any more.
    pub fn next(&self, limit: Duration) -> Result<Option<Show>, String> {
        match self.news.recv_timeout(limit) {
            Ok(news) => news,
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(GONE.into()),
        }
    }
}

impl Drop for Show {
    fn drop(&mut self) {
        if let Some(paste) = &self.paste {
            *lock(paste) = Paste::default();
        }
    }
}

impl Drop for ScreenEnd {
    fn drop(&mut self) {
        // Threads that hang may still hold on to the other clones.
        self.writer.close();
    }
}

const GONE: &str = "the network part ended";

/// The encoder gets no other bitrate than this, whatever the network part says.
fn sensible(bits: u32) -> u32 {
    bits.clamp(100_000, 500_000_000)
}

/// What the reading thread knows about the current client.
struct Client {
    state: Arc<Mutex<Shared>>,
    inputs: Option<Arc<SyncSender<Arrived>>>,
    heard: Heard,
    /// `None` if it may not have the clipboard.
    paste: Option<Arc<Mutex<Paste>>>,
}

/// What the client has copied, on its way to this desktop.
#[derive(Default)]
struct Paste {
    /// The newest one, while nobody takes it.
    waiting: Option<Text>,
    to: Option<Box<dyn Fn(Text) + Send>>,
}

struct Shared {
    state: State,
    /// The newest one that nobody has looked at.
    new_size: Option<DisplayMode>,
    /// What the client wants done, each at most once.
    specials: Vec<Special>,
    gone: Option<String>,
}

fn arrived(
    message: ToScreen,
    client: &mut Option<Client>,
    writer: &Writer,
    news: &mpsc::Sender<Result<Option<Show>, String>>,
    now: Now,
) -> Result<(), String> {
    match (message, client) {
        (ToScreen::Ready, _) => drop(news.send(Ok(None))),
        (ToScreen::Failed(why), _) => return Err(why),
        (ToScreen::Start(start), client) => {
            let mode = DisplayMode::try_from(start.mode).map_err(|e| e.to_string())?;
            let (new, show) = Show::new(start, mode, writer.clone(), now);
            *client = Some(new);
            drop(news.send(Ok(Some(show))));
        }
        (ToScreen::State(state), Some(client)) => {
            let bits = sensible(state.bits);
            lock(&client.state).state = State { bits, ..state };
        }
        (ToScreen::Gone(why), Some(client)) => {
            // Lets go of everything that the client held.
            client.inputs = None;
            lock(&client.state).gone.get_or_insert(why);
        }
        (ToScreen::Heard(when), Some(client)) => {
            // Not later than now, or a client that is silent would not count as one.
            client.heard.set(when.min(now()));
        }
        (ToScreen::Resize(mode), Some(client)) => {
            let mode = DisplayMode::try_from(mode).map_err(|e| e.to_string())?;
            lock(&client.state).new_size = Some(mode);
        }
        (ToScreen::Special(special), Some(client)) => {
            let specials = &mut lock(&client.state).specials;
            if !specials.contains(&special) {
                specials.push(special);
            }
        }
        (ToScreen::Paste(text), Some(client)) => {
            if let Some(paste) = &client.paste {
                let mut paste = lock(paste);
                match &paste.to {
                    Some(to) => to(text),
                    None => paste.waiting = Some(text),
                }
            }
        }
        (ToScreen::Input(input), Some(client)) => client.pass(Arrived::Input(input)),
        (ToScreen::Motion(motion), Some(client)) => client.pass(Arrived::Motion(motion)),
        (_, None) => return Err("the network part is confused".into()),
    }
    Ok(())
}

impl Client {
    fn pass(&mut self, arrived: Arrived) {
        let Some(inputs) = &self.inputs else {
            return;
        };
        let why = match (inputs.try_send(arrived), arrived) {
            (Ok(()), _) => return,
            // Newer movement makes up for it.
            (Err(TrySendError::Full(_)), Arrived::Motion(_)) => return,
            // Losing one of these could leave a key held.
            (Err(TrySendError::Full(_)), Arrived::Input(_)) => "too much input",
            (Err(TrySendError::Disconnected(_)), _) => "the mouse and keyboard stopped",
        };
        self.inputs = None;
        lock(&self.state).gone.get_or_insert_with(|| why.into());
    }
}

/// Of the pictures of one session.
#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    pub sent: u32,
    pub skipped: u64,
    pub left_out: u64,
}

/// A client that wants a picture, as the part with the screen sees it.
pub struct Show {
    pub mode: DisplayMode,
    /// What the user calls the client.
    pub name: String,
    /// The client may use the mouse and keyboard.
    pub controls: bool,
    pub(crate) now: Now,
    /// Also right after a stream has ended and another one begins.
    pub(crate) counts: Cell<Counts>,
    sound: bool,
    writer: Writer,
    shared: Arc<Mutex<Shared>>,
    inputs: Option<Inputs>,
    /// For keys that the client only asks for. Gone when the client is.
    keys: Weak<SyncSender<Arrived>>,
    said: News,
    paste: Option<Arc<Mutex<Paste>>>,
}

impl Show {
    fn new(start: Start, mode: DisplayMode, writer: Writer, now: Now) -> (Client, Self) {
        let state = State {
            taken: 0,
            bits: sensible(start.bits),
            every: 1,
            key: false,
            busy: false,
        };
        let shared = Arc::new(Mutex::new(Shared {
            state,
            new_size: None,
            specials: Vec::new(),
            gone: None,
        }));
        let heard = Heard::default();
        heard.set(now());
        let (sender, arrived) = sync_channel(input::MAX_WAITING);
        let sender = Arc::new(sender);
        let keys = Arc::downgrade(&sender);
        let client = Client {
            state: shared.clone(),
            inputs: start.input.then_some(sender),
            heard: heard.clone(),
            paste: start.clipboard.then(Arc::default),
        };
        let inputs = Inputs {
            arrived,
            heard,
            now,
        };
        let show = Self {
            mode,
            name: start.name,
            controls: start.input,
            now,
            counts: Cell::default(),
            sound: start.sound,
            said: News {
                writer: writer.clone(),
                last: Arc::default(),
                common: Arc::default(),
            },
            writer,
            shared,
            inputs: start.input.then_some(inputs),
            keys,
            paste: client.paste.clone(),
        };
        (client, show)
    }

    /// Says that the pictures have this size from now on, and not the one that the client
    /// wants. The next one has to be a keyframe.
    pub fn shows(&mut self, mode: DisplayMode) -> io::Result<()> {
        self.mode = mode;
        // They fit: none is larger than 8192.
        let [width, height, refresh_hz] =
            [mode.width(), mode.height(), mode.refresh_hz()].map(|v| v as u16);
        let mode = Mode {
            width,
            height,
            refresh_hz,
        };
        self.writer.to_network(&ToNetwork::Showing(mode))
    }

    /// The bitrate to start the encoder with, in bits per second.
    pub fn bits_per_second(&self) -> u32 {
        self.state().bits
    }

    /// What the client does with its mouse and keyboard, for a thread of its own. `None`
    /// the second time, and for clients that only watch.
    pub fn take_inputs(&mut self) -> Option<Inputs> {
        self.inputs.take()
    }

    pub fn news(&self) -> News {
        self.said.clone()
    }

    /// Sends the sound of this computer to the client. `None` if the client plays none.
    pub fn sound(&self) -> Option<Result<SoundSender, sound::Error>> {
        let writer = self.writer.clone();
        // This fails only if the network part is gone.
        let send = move |packet| drop(writer.to_network(&ToNetwork::Sound(packet)));
        self.sound.then(|| SoundSender::new(send))
    }

    /// Whether the client may have what is copied here, and the other way round. If not, nobody
    /// may read the clipboard for it.
    pub fn copies(&self) -> bool {
        self.paste.is_some()
    }

    /// Gives `to` what the client copies, from now on and until this is dropped. It must return
    /// quickly.
    pub fn paste(&self, to: impl Fn(Text) + Send + 'static) {
        let Some(paste) = &self.paste else {
            return;
        };
        let common = self.said.common.clone();
        let to = move |text: Text| {
            common.arrived(&text);
            to(text);
        };
        let mut paste = lock(paste);
        if let Some(text) = paste.waiting.take() {
            to(text);
        }
        paste.to = Some(Box::new(to));
    }

    /// The size that the client wants the screen in now, once for each wish. Of several,
    /// only the newest one counts.
    pub fn new_size(&self) -> Option<DisplayMode> {
        lock(&self.shared).new_size.take()
    }

    /// What the client wants done now, once for each wish.
    pub fn specials(&self) -> Vec<Special> {
        std::mem::take(&mut lock(&self.shared).specials)
    }

    /// Presses these keys together and lets go of them, after everything that the client has
    /// done so far. Nothing happens if it may only watch.
    pub fn press(&self, codes: &[u16]) {
        let Some(keys) = self.keys.upgrade() else {
            return;
        };
        let down = codes.iter().map(|code| (*code, true));
        let up = codes.iter().rev().map(|code| (*code, false));
        for (code, down) in down.chain(up) {
            // Without room, the session is about to end, and that lets go of everything.
            let _ = keys.try_send(Arrived::Input(Input::Key { code, down }));
        }
    }

    /// Why the client is gone, if it is.
    pub fn end_reason(&self) -> Option<String> {
        lock(&self.shared).gone.clone()
    }

    /// Ends the session, if the client has not done so, and tells it why. The next client
    /// can only come after this.
    pub fn end(self, reason: &str) {
        // If this fails, the network part is gone, and everybody hears that anyway.
        let _ = self.writer.to_network(&ToNetwork::End(reason.to_owned()));
    }

    pub(crate) fn state(&self) -> State {
        lock(&self.shared).state
    }

    pub(crate) fn send(&self, frame: &Frame, data: &[u8]) -> io::Result<()> {
        let head = frame.head(data.len()).map_err(io::Error::other)?;
        self.writer.write(&[&head, data])
    }
}

/// Tells the client about the mouse on this computer, and what is in front of the desktop.
#[derive(Clone)]
pub struct News {
    writer: Writer,
    last: Arc<Mutex<Last>>,
    common: Arc<Common>,
}

#[derive(Default)]
struct Last {
    look: Option<Option<Pointer>>,
    held: Option<bool>,
    cover: Option<Cover>,
}

impl News {
    /// What the pointer looks like, or `None` if that is not known.
    pub fn look(&self, pointer: Option<Pointer>) {
        let mut last = lock(&self.last);
        if last.look.as_ref() != Some(&pointer) {
            // This fails only if the network part is gone.
            let _ = self.writer.to_network(&ToNetwork::Look(pointer.clone()));
            last.look = Some(pointer);
        }
    }

    /// Whether a program holds the mouse.
    pub fn held(&self, held: bool) {
        let mut last = lock(&self.last);
        if last.held.replace(held) != Some(held) {
            let _ = self.writer.to_network(&ToNetwork::Held(held));
        }
    }

    /// Somebody has copied this here during the session, or something that is no text or may
    /// not be sent.
    pub fn copied(&self, copied: Option<Copied>) {
        if let Some(copied) = self.common.copied(copied) {
            let _ = self.writer.to_network(&ToNetwork::Copied(copied));
        }
    }

    /// What there is that this program can neither show nor control.
    pub fn covered(&self, cover: Option<Cover>) {
        let mut last = lock(&self.last);
        if std::mem::replace(&mut last.cover, cover) != cover {
            let _ = self.writer.to_network(&ToNetwork::Covered(cover));
        }
    }
}
