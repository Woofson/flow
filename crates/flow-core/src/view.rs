//! The client's side of a session: asks for video, receives it, and keeps it going.

use std::{
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU16, AtomicU32, Ordering},
    },
    time::Duration,
};

use flow_proto::{
    assemble::Frame,
    control::{Capability, Cover, Message, Mode, Numbers, Pointer, Special, System},
    sound,
};
use tokio::{sync::Notify, time};

use crate::{
    clock::Clock,
    connection::{Error, Receiver, Session},
    live::Now,
    picture::Picture,
};

/// How often the clocks are compared.
const PING: Duration = Duration::from_millis(200);
/// After this long, the user should know that something is wrong. The host answers every
/// ping, so more than a few lost ones mean that the network is in trouble.
const LONG: Duration = Duration::from_secs(1);

/// Why there is no new picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Nothing at all comes from the host.
    Silent,
    /// The host answers, but no whole picture comes.
    NoPicture,
}

/// What the side that shows the video wants from the host. Any thread can say so.
#[derive(Default)]
pub struct Wishes {
    keyframe: Notify,
    rate: Notify,
    every: AtomicU16,
    resize: Notify,
    size: Mutex<Option<Mode>>,
    limit: Notify,
    most: AtomicU32,
    special: Notify,
    specials: Mutex<Vec<Special>>,
}

impl Wishes {
    /// A frame could not be used, such as after a decoding error. The host is asked for a
    /// new keyframe.
    pub fn damaged(&self) {
        self.keyframe.notify_one();
    }

    /// Only one of this many pictures can be shown. A host since version 0.3 answers with
    /// [`Event::Rate`].
    pub fn one_of(&self, every: u16) {
        self.every.store(every, Ordering::Relaxed);
        self.rate.notify_one();
    }

    /// The screen should have this size from now on. A host with [`Capability::RESIZE`]
    /// answers with [`Event::Started`] if the size changes, and others never hear of it.
    pub fn resize(&self, mode: Mode) {
        *self.size.lock().unwrap_or_else(PoisonError::into_inner) = Some(mode);
        self.resize.notify_one();
    }

    /// The video should use no more than this many bits per second from now on, or whatever the
    /// host allows. One without [`Capability::LIMIT`] never hears of it.
    pub fn limit(&self, bits: Option<u32>) {
        let bits = bits.unwrap_or(0);
        if self.most.swap(bits, Ordering::Relaxed) != bits {
            self.limit.notify_one();
        }
    }

    /// The host should do this once. One that has not offered it never hears of it.
    pub fn special(&self, special: Special) {
        let mut all = self.specials.lock().unwrap_or_else(PoisonError::into_inner);
        if !all.contains(&special) {
            all.push(special);
        }
        self.special.notify_one();
    }
}

pub enum Event<'a> {
    /// Video in this format follows. Comes again if the size changes.
    Started { codec: Capability, mode: Mode },
    /// A frame that can be decoded.
    Frame {
        frame: Frame,
        /// From being shown on the host until now, once the clocks are compared.
        delay: Option<Duration>,
    },
    /// A packet with sound, and when its sound was played on the host, on our clock. That
    /// is only known once the clocks are compared.
    Sound(sound::Packet<'a>, Option<Duration>),
    /// What people call the host.
    Name(String),
    /// What runs on the host. Comes from hosts since version 0.10.
    System(System),
    /// How the host is doing. Comes regularly from hosts since version 0.2.
    Numbers(Numbers),
    /// The host sends one of this many pictures from now on.
    Rate(u16),
    /// The mouse pointer looks different now. `None` if the host does not know how.
    Pointer(Option<Pointer>),
    /// Whether a program on the host holds the mouse now.
    Held(bool),
    /// Something is there that the host can neither show nor control, or not any more.
    Covered(Option<Cover>),
    /// Something has been wrong for a while, or not any more.
    Trouble(Option<Trouble>),
}

/// Runs until the connection ends, and returns why. `event` must return quickly, because
/// packets wait meanwhile.
pub async fn view(
    session: Session,
    mode: Mode,
    now: Now,
    wishes: &Wishes,
    mut event: impl FnMut(Event),
) -> Error {
    let can = session.peer.capabilities.clone();
    let can_resize = can.contains(&Capability::RESIZE);
    let can_limit = can.contains(&Capability::LIMIT);
    let Session {
        mut sender,
        mut receiver,
        datagrams,
        ..
    } = session;
    let mut picture: Option<(u16, Picture)> = None;
    let mut clock = Clock::default();
    let mut ping = time::interval(PING);
    let mut heard = now();
    let mut good = now();
    let mut trouble = None;
    // Before the start, so that not even the first picture is too large.
    let mut limit = 0;
    let first = wishes.most.load(Ordering::Relaxed);
    if can_limit && first != limit {
        limit = first;
        if let Err(error) = sender.send(&Message::Limit { bits: first }).await {
            return last_words(&mut receiver, error).await;
        }
    }
    if let Err(error) = sender.send(&Message::Start { mode }).await {
        return last_words(&mut receiver, error).await;
    }
    loop {
        let wake = picture.as_ref().and_then(|(_, picture)| picture.wake());
        let wait = wake.map(|wake| wake.saturating_sub(now()));
        let result = tokio::select! {
            datagram = datagrams.receive() => datagram.map(|datagram| {
                heard = now();
                let datagram = datagram.as_ref();
                if datagram.first() == Some(&sound::KIND) {
                    if let Ok(packet) = sound::Packet::parse(datagram) {
                        let began = clock.offset().map(|offset| {
                            let micros = i128::from(packet.captured) - i128::from(offset.micros);
                            Duration::from_micros(micros.clamp(0, u64::MAX.into()) as u64)
                        });
                        event(Event::Sound(packet, began));
                    }
                    return;
                }
                // Before `Started`, it is not known what this belongs to. If something
                // is missing then, the host is asked for it later. A bad packet is lost.
                if let Some((_, picture)) = &mut picture {
                    let _ = picture.packet(datagram, now());
                }
            }),
            message = receiver.next() => {
              heard = now();
              match message {
                Ok(Message::Started { stream, codec, mode }) => {
                    // With the same number, only the size is new, and the frames go on.
                    if picture.as_ref().is_none_or(|(ours, _)| *ours != stream) {
                        picture = Some((stream, Picture::new(stream)));
                    }
                    event(Event::Started { codec, mode });
                    Ok(())
                }
                Ok(Message::Newest { stream, number }) => {
                    if let Some((ours, picture)) = &mut picture && *ours == stream {
                        picture.newest(number, now());
                    }
                    Ok(())
                }
                Ok(Message::About { name }) => {
                    event(Event::Name(name));
                    Ok(())
                }
                Ok(Message::System(system)) => {
                    event(Event::System(system));
                    Ok(())
                }
                Ok(Message::Numbers(numbers)) => {
                    if picture.as_ref().is_some_and(|(ours, _)| *ours == numbers.stream) {
                        event(Event::Numbers(numbers));
                    }
                    Ok(())
                }
                Ok(Message::Rate { stream, every }) => {
                    if picture.as_ref().is_some_and(|(ours, _)| *ours == stream) {
                        event(Event::Rate(every.max(1)));
                    }
                    Ok(())
                }
                Ok(Message::Held(held)) => {
                    event(Event::Held(held));
                    Ok(())
                }
                Ok(Message::Covered(cover)) => {
                    event(Event::Covered(cover));
                    Ok(())
                }
                Ok(Message::Pointer(pointer)) => {
                    event(Event::Pointer(pointer));
                    Ok(())
                }
                Ok(Message::Pong { sent, received, replied }) => {
                    clock.add(sent, received, replied, now().as_micros() as u64);
                    Ok(())
                }
                Ok(Message::Refused { reason }) => Err(Error::Refused(reason)),
                Ok(_) => Ok(()),
                Err(error) => Err(error),
              }
            },
            _ = ping.tick() => {
                let now = now();
                // Before `Started`, the host is still making the screen.
                let behind = picture.as_ref().is_some_and(|(_, picture)| picture.is_behind());
                if !behind {
                    good = now;
                }
                let long = |since: Duration| now.saturating_sub(since) >= LONG;
                let found = if long(heard) {
                    Some(Trouble::Silent)
                } else if long(good) {
                    Some(Trouble::NoPicture)
                } else {
                    None
                };
                if found != trouble {
                    trouble = found;
                    event(Event::Trouble(trouble));
                }
                sender.send(&Message::Ping { sent: now.as_micros() as u64 }).await
            }
            () = wishes.rate.notified() => match &picture {
                Some((stream, _)) => {
                    let every = wishes.every.load(Ordering::Relaxed);
                    sender.send(&Message::Rate { stream: *stream, every }).await
                }
                None => Ok(()),
            },
            () = wishes.resize.notified() => {
                let size = wishes.size.lock().unwrap_or_else(PoisonError::into_inner).take();
                match size {
                    Some(mode) if can_resize => sender.send(&Message::Resize { mode }).await,
                    _ => Ok(()),
                }
            }
            () = wishes.limit.notified() => {
                let bits = wishes.most.load(Ordering::Relaxed);
                if can_limit && bits != limit {
                    limit = bits;
                    sender.send(&Message::Limit { bits }).await
                } else {
                    Ok(())
                }
            }
            () = wishes.special.notified() => {
                let all = {
                    let mut all = wishes.specials.lock().unwrap_or_else(PoisonError::into_inner);
                    std::mem::take(&mut *all)
                };
                let mut result = Ok(());
                for special in all.into_iter().filter(|special| can.contains(&special.needs())) {
                    if result.is_ok() {
                        result = sender.send(&Message::Special(special)).await;
                    }
                }
                result
            }
            () = wishes.keyframe.notified() => {
                if let Some((_, picture)) = &mut picture {
                    picture.damaged();
                }
                Ok(())
            }
            () = time::sleep(wait.unwrap_or_default()), if wait.is_some() => Ok(()),
        };
        if let Err(error) = result {
            let error = last_words(&mut receiver, error).await;
            datagrams.close();
            return error;
        }
        let Some((stream, picture)) = &mut picture else {
            continue;
        };
        while let Some(frame) = picture.next_frame(now()) {
            let delay = clock.offset().map(|offset| {
                let here = i128::from(offset.micros) + now().as_micros() as i128;
                let micros = here - i128::from(frame.info.captured);
                Duration::from_micros(micros.clamp(0, u64::MAX.into()) as u64)
            });
            good = now();
            event(Event::Frame { frame, delay });
        }
        if let Some(number) = picture.recover(now()) {
            let recover = Message::Recover {
                stream: *stream,
                number,
            };
            if let Err(error) = sender.send(&recover).await {
                let error = last_words(&mut receiver, error).await;
                datagrams.close();
                return error;
            }
        }
    }
}

/// The host may have said why it ends the connection, in a message that arrived just
/// before the end and was not read yet.
async fn last_words(receiver: &mut Receiver, error: Error) -> Error {
    if matches!(error, Error::Refused(_)) {
        return error;
    }
    let read = async {
        loop {
            match receiver.next().await {
                Ok(Message::Refused { reason }) => return Some(reason),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    };
    // Reading ends at once when the connection is over. The limit is for other errors.
    match time::timeout(Duration::from_millis(100), read).await {
        Ok(Some(reason)) => Error::Refused(reason),
        _ => error,
    }
}
