//! The host's side of a video stream, from the client's request to its end.

use std::{
    error::Error as StdError,
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicU64, Ordering},
        mpsc::sync_channel,
    },
    time::Duration,
};

use flow_proto::{
    control::{Capability, HostTimes, MAX_TEXT, MAX_TIMES, Message, Mode, Numbers, Pointer},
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
    capture::{self, Capture, CapturedFrame},
    connection::{Datagrams, Error, Peer, Receiver, Sender, Session},
    display::DisplayMode,
    encode::{Encoded, Encoder},
    input::{self, Heard, Inputs},
    picture::is_after,
    sound::{self, SoundSender},
    stats::Times,
};

const STREAM: u16 = 1;
/// Extra packets per 100 data packets, which replace lost ones.
const EXTRA_PERCENT: usize = 20;
/// How long a client may take to say what it wants.
const START_LIMIT: Duration = Duration::from_secs(5);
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

/// Reads the clock that the capture uses for its times.
pub type Now = fn() -> Duration;

enum Order {
    Say(Message),
    End(String),
}

/// A client that has asked for video. Dropping it ends the connection.
pub struct Live {
    pub peer: Peer,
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
    /// When the last picture that was sent was shown.
    last_shown: Duration,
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
}

/// The newest news of one kind. `None` until there is any.
type News<T> = Arc<watch::Sender<Option<T>>>;

/// Tells the client about the mouse on this computer. Only the newest news count.
#[derive(Clone)]
pub struct MouseNews {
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

impl MouseNews {
    /// What the pointer looks like, or `None` if that is not known.
    pub fn look(&self, pointer: Option<Pointer>) {
        put(&self.look, pointer);
    }

    /// Whether a program holds the mouse.
    pub fn held(&self, held: bool) {
        put(&self.held, held);
    }
}

impl Live {
    /// Waits until the client says what it wants. `max` is the highest bitrate in bits
    /// per second. A client that asks for something impossible is told so.
    pub async fn begin(mut session: Session, max: u32, now: Now) -> Result<Self, Error> {
        if !session.peer.capabilities.contains(&Capability::HEVC) {
            session
                .refuse("this host sends HEVC, which the client cannot show")
                .await;
            return Err(Error::Protocol("a client without HEVC"));
        }
        let start = async {
            loop {
                match session.receiver.next().await? {
                    Message::Start { mode } => return Ok(mode),
                    Message::Ping { sent } => pong(&mut session.sender, sent, now).await?,
                    _ => {}
                }
            }
        };
        let wanted = timeout(START_LIMIT, start)
            .await
            .unwrap_or(Err(Error::TimedOut))?;
        let [width, height, hz] = [wanted.width, wanted.height, wanted.refresh_hz].map(u32::from);
        let mode = match DisplayMode::new(width, height, hz) {
            Ok(mode) => mode,
            Err(why) => {
                session.refuse(&why.to_string()).await;
                return Err(Error::Protocol("display mode"));
            }
        };
        let Session {
            peer,
            sender,
            receiver,
            datagrams,
        } = session;
        let asked = Arc::new(AtomicU64::new(NOTHING));
        let every = Arc::new(AtomicU16::new(1));
        let (orders, inbox) = mpsc::channel(8);
        let (look, looks) = watch::channel(None);
        let (held, holds) = watch::channel(None);
        let mouse = MouseNews {
            look: Arc::new(look),
            held: Arc::new(held),
        };
        let heard = Heard::default();
        heard.set(now());
        let inputs = peer.capabilities.contains(&Capability::INPUT).then(|| {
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
                heard,
            },
            now,
        );
        Ok(Self {
            peer,
            mode,
            datagrams,
            orders,
            control: tokio::spawn(control),
            runtime: Handle::current(),
            now,
            asked,
            every,
            last_shown: Duration::ZERO,
            packetizer: Packetizer::default(),
            next: 0,
            last_key: None,
            last_sent: now(),
            told_still: true,
            wants_key: false,
            busy_since: None,
            bitrate: Bitrate::new(max, now()),
            times: Vec::new(),
            last_told: now(),
            inputs,
            mouse,
        })
    }

    /// The bitrate to start the encoder with, in bits per second.
    pub fn bits_per_second(&self) -> u32 {
        self.bitrate.current()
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
        let datagrams = self.datagrams.clone();
        let plays = self.peer.capabilities.contains(&Capability::SOUND);
        // This fails only if the client is gone.
        plays.then(|| SoundSender::new(move |packet| drop(datagrams.send(packet))))
    }

    /// Why the client is gone, if it is.
    pub fn end_reason(&self) -> Option<Error> {
        self.datagrams.end_reason()
    }

    /// Tells the client what people call this computer.
    pub fn introduce(&self, name: &str) {
        let mut name = name.to_owned();
        while name.len() > MAX_TEXT {
            name.pop();
        }
        self.say(Message::About { name });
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
    pub fn end(mut self, reason: &str) {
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
        self.bitrate.step(now, self.datagrams.path(), stuck)
    }

    fn every(&self) -> u32 {
        self.every.load(Ordering::Relaxed).into()
    }

    fn is_too_early(&self, shown: Duration, now: Duration) -> bool {
        let one = Duration::from_secs(1) / self.mode.refresh_hz();
        too_early(self.every(), one, shown, self.last_shown, now)
    }

    /// Whether the client needs a keyframe that is not on its way yet.
    fn needs_key(&mut self) -> bool {
        let asked = self.asked.swap(NOTHING, Ordering::Relaxed);
        if let Ok(number) = u32::try_from(asked) {
            self.wants_key |= self.last_key.is_none_or(|key| !is_after(key, number));
        }
        self.wants_key
    }

    fn send(&mut self, frame: &Encoded<'_>, captured: Duration) -> Result<(), Error> {
        let info = FrameInfo {
            stream: STREAM,
            number: self.next,
            keyframe: frame.key,
            profile: Profile::Game,
            captured: micros(captured),
        };
        // An even number, as the error correction needs.
        let piece = self.datagrams.max_len().saturating_sub(HEADER_LEN) & !1;
        let packets = self
            .packetizer
            .split(&info, frame.data, piece.min(DEFAULT_PIECE), EXTRA_PERCENT)
            .map_err(|_| Error::Protocol("own frame"))?;
        for packet in packets {
            self.datagrams.send(packet)?;
        }
        self.bitrate.sent(frame.data.len());
        if frame.key {
            self.last_key = Some(self.next);
            self.wants_key = false;
        }
        self.next = self.next.wrapping_add(1);
        self.last_sent = (self.now)();
        self.told_still = false;
        Ok(())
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
    heard: Heard,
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
                    Ok(())
                }
                Ok(Message::Rate { stream: STREAM, every: wanted }) => {
                    let wanted = wanted.clamp(1, MOST_LEFT_OUT);
                    told.every.store(wanted, Ordering::Relaxed);
                    sender.send(&Message::Rate { stream: STREAM, every: wanted }).await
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

/// Why a stream ended without an error on this side.
#[derive(Debug)]
pub enum End {
    /// The client left, or its connection broke.
    Gone(Error),
    /// `stop` said so.
    Stopped,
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
    /// Cutting it into packets and handing them to the network.
    pub send: Times,
    /// From being shown or captured, whichever was first, until it was handed to the
    /// network.
    pub total: Times,
}

/// Whether a client that wants one of `every` pictures does not want this one, unless it
/// turns out to be the last one for now. This goes by time and not by counting, because
/// the pictures may come more slowly than the screen, which has one in `one`, could show.
fn too_early(every: u32, one: Duration, shown: Duration, last: Duration, now: Duration) -> bool {
    let next = last + one * every;
    every > 1 && shown + one / 2 < next && now < next + one / 2
}

fn shown_at(info: &capture::FrameInfo) -> Duration {
    info.presented.map_or(info.ready, |p| p.min(info.ready))
}

/// Sends what `capture` sees until the client leaves or `stop` returns true. The encoder
/// must have been made with the bitrate from `Live::bits_per_second`.
///
/// Late frames are never queued. While the last ones are still waiting to leave, only
/// the newest picture is kept, and it is not encoded before there is room. The same
/// happens to pictures that come too soon for a client that wants fewer.
pub fn stream<C, E>(
    live: &mut Live,
    capture: &mut C,
    encoder: &mut E,
    mut stop: impl FnMut() -> bool,
    report: &mut Report,
) -> Result<End, Box<dyn StdError>>
where
    C: Capture<Error: 'static>,
    E: Encoder<Image = <C::Frame as CapturedFrame>::Image, Error: 'static>,
{
    let now = live.now;
    let mode = |v: u32| v as u16;
    live.say(Message::Started {
        stream: STREAM,
        codec: Capability::HEVC,
        mode: Mode {
            width: mode(live.mode.width()),
            height: mode(live.mode.height()),
            refresh_hz: mode(live.mode.refresh_hz()),
        },
    });
    report.lowest = live.bits_per_second();
    report.last = report.lowest;
    let mut newest: Option<C::Frame> = None;
    loop {
        if stop() {
            return Ok(End::Stopped);
        }
        if let Some(reason) = live.end_reason() {
            return Ok(End::Gone(reason));
        }
        let wait = if newest.is_some() { 1 } else { 10 };
        if let Some(frame) = capture.next_frame(Duration::from_millis(wait))?
            && newest.replace(frame).is_some()
        {
            if live.every() > 1 {
                report.left_out += 1;
            } else {
                report.skipped += 1;
            }
        }
        let start = now();
        let busy = live.is_busy(start);
        if let Some(bits) = live.new_bitrate(start) {
            encoder.set_bitrate(bits)?;
            report.lowest = report.lowest.min(bits);
            report.last = bits;
        }
        live.tell(start);
        if busy {
            continue;
        }
        let key = live.needs_key();
        // A slow client often needs a keyframe. Sending it at once would only make things
        // worse, so it waits for its turn too.
        let shown = newest.as_ref().map(|frame| shown_at(&frame.info()));
        if (shown.is_some() || key) && live.is_too_early(shown.unwrap_or(start), start) {
            continue;
        }
        let frame = newest.take();
        let (encoded, shown, ready) = match &frame {
            Some(frame) => {
                let info = frame.info();
                if let Some(time) = info.presented.and_then(|p| info.ready.checked_sub(p)) {
                    report.capture.add(time);
                }
                report.wait.add(start.saturating_sub(info.ready));
                let shown = shown_at(&info);
                (encoder.encode(frame.image(), key)?, shown, info.ready)
            }
            // The picture is still, but the client has lost it.
            None if key && live.last_key.is_some() => (encoder.repeat(true)?, start, start),
            None => {
                live.is_still(start);
                continue;
            }
        };
        live.last_shown = shown;
        let done = now();
        if live.times.len() < MAX_TIMES {
            let part = |from: Duration, to: Duration| {
                u32::try_from(to.saturating_sub(from).as_micros()).unwrap_or(u32::MAX)
            };
            live.times.push(HostTimes {
                number: live.next,
                capture: part(shown, ready),
                encode: part(ready, done),
            });
        }
        if let Err(error) = live.send(&encoded, shown) {
            return live
                .end_reason()
                .map(|reason| Ok(End::Gone(reason)))
                .unwrap_or(Err(error.into()));
        }
        let sent = now();
        report.frames += 1;
        report.keyframes += u64::from(encoded.key);
        report.bytes += encoded.data.len() as u64;
        report.copy.add(encoded.import_time);
        report.encode.add(encoded.encode_time);
        report.send.add(sent.saturating_sub(done));
        report.total.add(sent.saturating_sub(shown));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pictures that come `apart`, on a screen with 8 ms for each, looked at every ms.
    fn sent(every: u32, apart: u64, count: u64) -> Vec<u64> {
        let ms = Duration::from_millis;
        let (mut sent, mut last, mut held) = (Vec::new(), ms(0), None);
        for now in 1000..1000 + apart * count + 100 {
            let picture = (now - 1000) / apart;
            if (now - 1000) % apart == 0 && picture < count {
                held = Some((picture, ms(now)));
            }
            if let Some((picture, shown)) = held
                && !too_early(every, ms(8), shown, last, ms(now))
            {
                (held, last) = (None, shown);
                sent.push(picture);
            }
        }
        sent
    }

    #[test]
    fn a_slow_client_gets_even_steps_and_the_last_picture() {
        assert_eq!(sent(1, 8, 5), [0, 1, 2, 3, 4]);
        assert_eq!(sent(2, 8, 7), [0, 2, 4, 6]);
        assert_eq!(sent(2, 8, 8), [0, 2, 4, 6, 7]);
        assert_eq!(sent(4, 8, 8), [0, 4, 7]);
        // A game that is this slow anyway loses nothing.
        assert_eq!(sent(2, 16, 5), [0, 1, 2, 3, 4]);
        assert_eq!(sent(2, 17, 5), [0, 1, 2, 3, 4]);
    }
}
