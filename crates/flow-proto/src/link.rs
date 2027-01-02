//! Messages between the two parts of a host on one computer: the one that talks to the
//! network, and the one that has the screen.
//!
//! Both are the same version of the same program, so nothing here has to stay as it is.
//! But the network part is the one that strangers can reach, so the other one trusts it
//! no more than the network: every length has a limit, and every value is checked.
//!
//! Each message is a type (1 byte), a length (4 bytes) and that many bytes.

use std::time::Duration;

use crate::{
    Error,
    clipboard::{Copied, MAX_COPY, Text},
    control::{Cover, MAX_TEXT, Message, Mode, Pointer, Special},
    input::{Input, Motion},
    read::Reader,
    video::MAX_FRAME,
};

pub const HEADER_LEN: usize = 5;
/// The longest message to the part with the screen: a copied text.
pub const MAX_TO_SCREEN: usize = MAX_COPY;
/// The longest message to the network part.
pub const MAX_TO_NETWORK: usize = FRAME_LEN + MAX_FRAME;
/// A sound packet has to fit into one packet of the network.
const MAX_SOUND: usize = 2048;

const READY: u8 = 1;
const FAILED: u8 = 2;
const START: u8 = 3;
const STATE: u8 = 4;
const INPUT: u8 = 5;
const MOTION: u8 = 6;
const HEARD: u8 = 7;
const GONE: u8 = 8;
const RESIZE: u8 = 9;
const SPECIAL: u8 = 10;
const PASTE: u8 = 11;

const FRAME: u8 = 1;
const SOUND: u8 = 2;
const LOOK: u8 = 3;
const HELD: u8 = 4;
const END: u8 = 5;
const SHOWING: u8 = 6;
const COVERED: u8 = 7;
const COPIED: u8 = 8;
const TOO_LONG: u8 = 9;

/// What the network part says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToScreen {
    /// It listens for clients now.
    Ready,
    /// It cannot go on, and why.
    Failed(String),
    /// A client wants a picture. Everything after this is about it, until `End` was
    /// answered with the next `Start`.
    Start(Start),
    State(State),
    Input(Input),
    Motion(Motion),
    /// When the client was last heard, on the clock of this computer.
    Heard(Duration),
    /// The client is gone, and why. `End` still has to follow.
    Gone(String),
    /// The client wants the screen in this size from now on. If the pictures get another size
    /// than before, `Showing` says which.
    Resize(Mode),
    /// The client wants this once, and is allowed to.
    Special(Special),
    /// The client has copied this, and it may be pasted here.
    Paste(Text),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub mode: Mode,
    /// Bits per second.
    pub bits: u32,
    /// The client has a mouse and keyboard for this computer.
    pub input: bool,
    /// The client plays sound.
    pub sound: bool,
    /// The client may have what is copied here, and the other way round.
    pub clipboard: bool,
    /// What the user calls the client.
    pub name: String,
}

/// What the network can take at the moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    /// How many frames of this session were taken so far. Wraps around.
    pub taken: u32,
    /// Bits per second.
    pub bits: u32,
    /// The client wants one of this many pictures.
    pub every: u16,
    /// The next frame has to be a keyframe.
    pub key: bool,
    /// The last frames have not left yet, so no new one should be made.
    pub busy: bool,
}

/// What the part with the screen says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToNetwork {
    /// An encoded picture.
    Frame(Frame, Vec<u8>),
    /// A sound packet, ready for the client.
    Sound(Vec<u8>),
    /// What the pointer looks like, or `None` if that is not known.
    Look(Option<Pointer>),
    /// Whether a program holds the mouse.
    Held(bool),
    /// The pictures from now on have this size, and not the one from before.
    Showing(Mode),
    /// Something is there that this part can neither show nor control.
    Covered(Option<Cover>),
    /// Somebody has copied this here. Only for clients that may have it.
    Copied(Copied),
    /// The session is over on this side, and why. Always the last word about a client.
    End(String),
}

/// When things happened to a frame, on the clock of this computer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// It was on the screen, or captured if that was earlier.
    pub shown: Duration,
    /// It was captured.
    pub ready: Duration,
    /// Encoding began.
    pub start: Duration,
    /// Encoding was done.
    pub done: Duration,
    /// From being shown until we were told, for screens that tell when that was.
    pub capture: Option<Duration>,
    pub copy: Duration,
    pub encode: Duration,
    /// Not sent so far because the network was busy and a newer one came.
    pub skipped: u64,
    /// Not sent so far because the client cannot show that many.
    pub left_out: u64,
    pub key: bool,
    /// The same picture as before, for a client that has lost it.
    pub again: bool,
}

const NOTHING: u64 = u64::MAX;
/// Nine numbers and two yes or no.
const FRAME_LEN: usize = 9 * 8 + 2;

fn micros(time: Duration) -> u64 {
    // Half a million years.
    time.as_micros() as u64
}

fn yes(reader: &mut Reader<'_>) -> Result<bool, Error> {
    match reader.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::Invalid("yes or no")),
    }
}

/// Cuts a text that is too long.
fn text(text: &str) -> &[u8] {
    let mut end = text.len().min(MAX_TEXT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text.as_bytes()[..end]
}

fn read_text(bytes: &[u8]) -> Result<String, Error> {
    if bytes.len() > MAX_TEXT {
        return Err(Error::TooLarge("text"));
    }
    let text = str::from_utf8(bytes).map_err(|_| Error::Invalid("text"))?;
    Ok(text.to_owned())
}

/// Nothing may be left of a message.
fn empty(rest: &Reader<'_>) -> Result<(), Error> {
    match rest.0 {
        [] => Ok(()),
        _ => Err(Error::Invalid("length")),
    }
}

fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(HEADER_LEN + body.len());
    message.push(kind);
    message.extend((body.len() as u32).to_be_bytes());
    message.extend(body);
    message
}

/// Reads the type and the length of a message that may have `max` bytes.
pub fn header(bytes: [u8; HEADER_LEN], max: usize) -> Result<(u8, usize), Error> {
    let mut reader = Reader(&bytes);
    let (kind, len) = (reader.u8()?, reader.u32()? as usize);
    if len > max {
        return Err(Error::TooLarge("message between the parts of the host"));
    }
    Ok((kind, len))
}

impl ToScreen {
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        Ok(match self {
            Self::Ready => message(READY, &[]),
            Self::Failed(why) => message(FAILED, text(why)),
            Self::Start(start) => {
                let Mode {
                    width,
                    height,
                    refresh_hz,
                } = start.mode;
                let mut body = Vec::new();
                let mode = [width, height, refresh_hz];
                body.extend(mode.into_iter().flat_map(u16::to_be_bytes));
                body.extend(start.bits.to_be_bytes());
                body.extend([start.input, start.sound, start.clipboard].map(u8::from));
                body.extend(text(&start.name));
                message(START, &body)
            }
            Self::State(state) => {
                let mut body = Vec::new();
                body.extend(state.taken.to_be_bytes());
                body.extend(state.bits.to_be_bytes());
                body.extend(state.every.to_be_bytes());
                body.extend([u8::from(state.key), u8::from(state.busy)]);
                message(STATE, &body)
            }
            Self::Input(input) => message(INPUT, &input.to_bytes()?),
            Self::Motion(motion) => message(MOTION, &motion.to_datagram()),
            Self::Heard(when) => message(HEARD, &micros(*when).to_be_bytes()),
            Self::Gone(why) => message(GONE, text(why)),
            Self::Resize(mode) => message(RESIZE, &mode.to_bytes().collect::<Vec<_>>()),
            Self::Special(special) => message(SPECIAL, &[special.to_byte()]),
            Self::Paste(text) => message(PASTE, text.as_str().as_bytes()),
        })
    }

    /// Reads what follows the header.
    pub fn parse(kind: u8, body: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader(body);
        let read = match kind {
            READY => Self::Ready,
            FAILED => return read_text(body).map(Self::Failed),
            GONE => return read_text(body).map(Self::Gone),
            PASTE => return Text::read(body).map(Self::Paste),
            START => {
                return Ok(Self::Start(Start {
                    mode: Mode {
                        width: reader.u16()?,
                        height: reader.u16()?,
                        refresh_hz: reader.u16()?,
                    },
                    bits: reader.u32()?,
                    input: yes(&mut reader)?,
                    sound: yes(&mut reader)?,
                    clipboard: yes(&mut reader)?,
                    name: read_text(reader.0)?,
                }));
            }
            STATE => Self::State(State {
                taken: reader.u32()?,
                bits: reader.u32()?,
                every: reader.u16()?,
                key: yes(&mut reader)?,
                busy: yes(&mut reader)?,
            }),
            INPUT => {
                return match Input::parse(body)? {
                    Some((Input::Unknown(_), _)) => Err(Error::Invalid("input type")),
                    Some((input, len)) if len == body.len() => Ok(Self::Input(input)),
                    Some(_) => Err(Error::Invalid("length")),
                    None => Err(Error::TooShort),
                };
            }
            MOTION => return Motion::from_datagram(body).map(Self::Motion),
            HEARD => Self::Heard(Duration::from_micros(reader.u64()?)),
            RESIZE => Self::Resize(Mode::read(&mut reader)?),
            SPECIAL => Self::Special(Special::from_byte(reader.u8()?)?),
            _ => return Err(Error::Invalid("message type")),
        };
        empty(&reader)?;
        Ok(read)
    }
}

impl Frame {
    /// The message for a frame with `len` bytes, up to those.
    pub fn head(&self, len: usize) -> Result<Vec<u8>, Error> {
        if len > MAX_FRAME {
            return Err(Error::TooLarge("frame"));
        }
        let numbers = [
            micros(self.shown),
            micros(self.ready),
            micros(self.start),
            micros(self.done),
            self.capture.map_or(NOTHING, micros),
            micros(self.copy),
            micros(self.encode),
            self.skipped,
            self.left_out,
        ];
        let mut head = Vec::with_capacity(HEADER_LEN + FRAME_LEN);
        head.push(FRAME);
        head.extend(((FRAME_LEN + len) as u32).to_be_bytes());
        head.extend(numbers.into_iter().flat_map(u64::to_be_bytes));
        head.extend([u8::from(self.key), u8::from(self.again)]);
        Ok(head)
    }

    fn read(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let mut time = || reader.u64().map(Duration::from_micros);
        let [shown, ready, start, done] = [time()?, time()?, time()?, time()?];
        let capture = time()?;
        let [copy, encode] = [time()?, time()?];
        Ok(Self {
            shown,
            ready,
            start,
            done,
            capture: (capture != Duration::from_micros(NOTHING)).then_some(capture),
            copy,
            encode,
            skipped: reader.u64()?,
            left_out: reader.u64()?,
            key: yes(reader)?,
            again: yes(reader)?,
        })
    }
}

impl ToNetwork {
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        Ok(match self {
            Self::Frame(frame, data) => {
                let mut message = frame.head(data.len())?;
                message.extend(data);
                message
            }
            Self::Sound(packet) if packet.len() > MAX_SOUND => {
                return Err(Error::TooLarge("sound packet"));
            }
            Self::Sound(packet) => message(SOUND, packet),
            Self::Look(pointer) => message(LOOK, &Message::Pointer(pointer.clone()).to_bytes()?),
            Self::Held(held) => message(HELD, &[(*held).into()]),
            Self::Showing(mode) => {
                let mode = [mode.width, mode.height, mode.refresh_hz];
                let body: Vec<_> = mode.into_iter().flat_map(u16::to_be_bytes).collect();
                message(SHOWING, &body)
            }
            Self::Covered(cover) => message(COVERED, &[Cover::to_byte(*cover)]),
            Self::Copied(Copied::Text(text)) => message(COPIED, text.as_str().as_bytes()),
            Self::Copied(Copied::TooLong) => message(TOO_LONG, &[]),
            Self::End(why) => message(END, text(why)),
        })
    }

    /// Reads what follows the header.
    pub fn parse(kind: u8, mut body: Vec<u8>) -> Result<Self, Error> {
        match kind {
            FRAME => {
                let frame = Frame::read(&mut Reader(&body))?;
                if body.len() == FRAME_LEN {
                    return Err(Error::Invalid("empty frame"));
                }
                body.drain(..FRAME_LEN);
                Ok(Self::Frame(frame, body))
            }
            SOUND if body.len() > MAX_SOUND => Err(Error::TooLarge("sound packet")),
            SOUND => Ok(Self::Sound(body)),
            LOOK => match Message::parse(&body)? {
                Some((Message::Pointer(pointer), len)) if len == body.len() => {
                    Ok(Self::Look(pointer))
                }
                Some(_) => Err(Error::Invalid("pointer")),
                None => Err(Error::TooShort),
            },
            HELD => {
                let mut reader = Reader(&body);
                let held = yes(&mut reader)?;
                empty(&reader)?;
                Ok(Self::Held(held))
            }
            SHOWING => {
                let mut reader = Reader(&body);
                let mode = Mode {
                    width: reader.u16()?,
                    height: reader.u16()?,
                    refresh_hz: reader.u16()?,
                };
                empty(&reader)?;
                Ok(Self::Showing(mode))
            }
            COVERED => {
                let mut reader = Reader(&body);
                let cover = Cover::from_byte(reader.u8()?)?;
                empty(&reader)?;
                Ok(Self::Covered(cover))
            }
            COPIED => Text::read(&body).map(|text| Self::Copied(Copied::Text(text))),
            TOO_LONG => empty(&Reader(&body)).map(|()| Self::Copied(Copied::TooLong)),
            END => read_text(&body).map(Self::End),
            _ => Err(Error::Invalid("message type")),
        }
    }
}
