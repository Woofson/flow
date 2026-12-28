//! The connection between the two parts of a host: the one that talks to the network, and
//! the one that has the screen. They are two programs with two pipes between them.
//!
//! Frames are never queued here. The part with the screen makes the next one only after
//! the network part has said that it took the last one, and that there is room.
//!
//! On Windows, a second part with the screen can take over for a while, because an ordinary
//! program cannot see prompts for permission and the lock screen.

use std::{
    io::{self, Read, Write},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::Duration,
};

use flow_proto::{
    control::Pointer,
    link::{
        Frame, HEADER_LEN, MAX_TO_NETWORK, MAX_TO_SCREEN, Start, State, ToNetwork, ToScreen, header,
    },
};

use crate::{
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
    Message(ToNetwork),
    /// There is something new to look at.
    Nudge,
    /// The part with the screen is gone.
    Closed,
    /// Another part has the screen until it leaves. The number tells it from others.
    Other(u32, Writer),
    FromOther(u32, ToNetwork),
    OtherLeft(u32),
}

/// Brings another part that has the screen for a while.
#[derive(Clone)]
pub struct Others {
    events: SyncSender<Event>,
    count: Arc<AtomicU32>,
}

impl Others {
    /// It gets the client that is there now, and the first part gets that back when this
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
    pub(crate) writer: Writer,
    pub(crate) inbox: Receiver<Event>,
    nudge: Nudge,
}

impl NetworkEnd {
    pub fn new(
        mut input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
    ) -> io::Result<Self> {
        let (send, inbox) = sync_channel(WAITING);
        let nudge = Nudge(send.clone());
        thread::Builder::new().name("link".into()).spawn(move || {
            while let Ok(message) = read(&mut input, MAX_TO_NETWORK, ToNetwork::parse) {
                if send.send(Event::Message(message)).is_err() {
                    return;
                }
            }
            let _ = send.send(Event::Closed);
        })?;
        Ok(Self {
            writer: Writer::new(output),
            inbox,
            nudge,
        })
    }

    pub fn nudge(&self) -> Nudge {
        self.nudge.clone()
    }

    pub fn others(&self) -> Others {
        Others {
            events: self.nudge.0.clone(),
            count: Arc::default(),
        }
    }

    /// Says that this part listens for clients.
    pub fn ready(&self) -> io::Result<()> {
        self.writer.to_screen(&ToScreen::Ready)
    }

    /// Says why this part cannot go on.
    pub fn failed(&self, why: &str) -> io::Result<()> {
        self.writer.to_screen(&ToScreen::Failed(why.to_owned()))
    }

    /// Whether the part with the screen is gone. Only for the time between two clients:
    /// what it says then is about nobody, and is thrown away.
    pub fn is_closed(&self) -> bool {
        loop {
            match self.inbox.try_recv() {
                Ok(Event::Closed) | Err(mpsc::TryRecvError::Disconnected) => return true,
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
    inputs: Option<SyncSender<Arrived>>,
    heard: Heard,
}

struct Shared {
    state: State,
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
            let [width, height, hz] =
                [start.mode.width, start.mode.height, start.mode.refresh_hz].map(u32::from);
            let mode = DisplayMode::new(width, height, hz).map_err(|e| e.to_string())?;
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

/// A client that wants a picture, as the part with the screen sees it.
pub struct Show {
    pub mode: DisplayMode,
    /// What the user calls the client.
    pub name: String,
    pub(crate) now: Now,
    sound: bool,
    writer: Writer,
    shared: Arc<Mutex<Shared>>,
    inputs: Option<Inputs>,
    mouse: MouseNews,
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
        let shared = Arc::new(Mutex::new(Shared { state, gone: None }));
        let heard = Heard::default();
        heard.set(now());
        let (sender, arrived) = sync_channel(input::MAX_WAITING);
        let client = Client {
            state: shared.clone(),
            inputs: start.input.then_some(sender),
            heard: heard.clone(),
        };
        let inputs = Inputs {
            arrived,
            heard,
            now,
        };
        let show = Self {
            mode,
            name: start.name,
            now,
            sound: start.sound,
            mouse: MouseNews {
                writer: writer.clone(),
                last: Arc::default(),
            },
            writer,
            shared,
            inputs: start.input.then_some(inputs),
        };
        (client, show)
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

    pub fn mouse(&self) -> MouseNews {
        self.mouse.clone()
    }

    /// Sends the sound of this computer to the client. `None` if the client plays none.
    pub fn sound(&self) -> Option<Result<SoundSender, sound::Error>> {
        let writer = self.writer.clone();
        // This fails only if the network part is gone.
        let send = move |packet| drop(writer.to_network(&ToNetwork::Sound(packet)));
        self.sound.then(|| SoundSender::new(send))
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

/// Tells the client about the mouse on this computer.
#[derive(Clone)]
pub struct MouseNews {
    writer: Writer,
    last: Arc<Mutex<Last>>,
}

#[derive(Default)]
struct Last {
    look: Option<Option<Pointer>>,
    held: Option<bool>,
}

impl MouseNews {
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
}
