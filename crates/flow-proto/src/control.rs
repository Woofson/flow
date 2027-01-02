//! Messages on the reliable control stream.
//!
//! Each one is a type (2 bytes), a length (4 bytes) and that many bytes. A newer minor
//! version can add message types, which older programs skip, and add fields at the end
//! of a message, which older programs do not read.

use crate::{Error, read::Reader};

pub const VERSION: Version = Version {
    major: 0,
    minor: 12,
};
pub const MAX_BODY: usize = 64 * 1024;
pub const MAX_CAPABILITIES: usize = 256;
pub const MAX_TEXT: usize = 1024;
pub const MAX_TIMES: usize = 1024;
/// The longest side of a pointer, so that every one fits into a message.
pub const MAX_POINTER: u16 = 127;

const HEADER_LEN: usize = 6;
const HELLO: u16 = 1;
const REFUSED: u16 = 2;
const PING: u16 = 3;
const PONG: u16 = 4;
const START: u16 = 5;
const STARTED: u16 = 6;
const NEWEST: u16 = 7;
const RECOVER: u16 = 8;
// Since version 0.2.
const ABOUT: u16 = 9;
const NUMBERS: u16 = 10;
// Since version 0.3.
const RATE: u16 = 11;
// Since version 0.4.
const POINTER: u16 = 12;
const HELD: u16 = 13;
// Since version 0.6.
const COVERED: u16 = 14;
// Since version 0.7.
const RESIZE: u16 = 15;
// Since version 0.8.
const SPECIAL: u16 = 16;
// Since version 0.9.
const PAIR: u16 = 17;
const PROOF: u16 = 18;
// Since version 0.10.
const SYSTEM: u16 = 19;
// Since version 0.11.
const LIMIT: u16 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u16,
    pub minor: u16,
}

impl Version {
    /// Programs understand each other if the major version is the same.
    pub fn works_with(self, other: Self) -> bool {
        self.major == other.major
    }
}

/// Something that one side can do. Numbers that this version does not know are kept,
/// and mean nothing to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability(pub u16);

impl Capability {
    pub const H264: Self = Self(1);
    pub const HEVC: Self = Self(2);
    pub const HEVC_444: Self = Self(3);
    pub const AV1: Self = Self(4);
    /// The host takes input, and the client shows the pointer itself.
    pub const INPUT: Self = Self(5);
    /// The host sends its sound, and the client plays it.
    pub const SOUND: Self = Self(6);
    /// The host can give its screen another size while video runs.
    pub const RESIZE: Self = Self(7);
    /// The host can lock itself.
    pub const LOCK: Self = Self(8);
    /// The host can do what Ctrl+Alt+Del does there.
    pub const CTRL_ALT_DEL: Self = Self(9);
    /// The host keeps the video below a bitrate that the client names.
    pub const LIMIT: Self = Self(10);
    /// Text that is copied on one side can be pasted on the other, see [`crate::clipboard`].
    pub const CLIPBOARD: Self = Self(11);
}

/// Size and refresh rate of a picture. Any numbers can come from the network, so check
/// them before use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
}

/// What a host that was not installed cannot reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    /// Windows asks for permission.
    Prompt,
    /// The computer is locked.
    Locked,
    /// A program that runs as administrator is in front. It can be seen, but Windows takes no
    /// mouse and no keys from the host until another one is in front.
    Administrator,
}

impl Cover {
    pub(crate) fn to_byte(cover: Option<Self>) -> u8 {
        match cover {
            None => 0,
            Some(Self::Prompt) => 1,
            Some(Self::Locked) => 2,
            Some(Self::Administrator) => 3,
        }
    }

    pub(crate) fn from_byte(byte: u8) -> Result<Option<Self>, Error> {
        match byte {
            0 => Ok(None),
            1 => Ok(Some(Self::Prompt)),
            2 => Ok(Some(Self::Locked)),
            3 => Ok(Some(Self::Administrator)),
            _ => Err(Error::Invalid("cover")),
        }
    }
}

/// What the computer in front of the user does itself when its keys are pressed, so that the
/// host has to be asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Special {
    Lock,
    CtrlAltDel,
}

impl Special {
    /// What a host has to offer for this.
    pub fn needs(self) -> Capability {
        match self {
            Self::Lock => Capability::LOCK,
            Self::CtrlAltDel => Capability::CTRL_ALT_DEL,
        }
    }

    pub(crate) fn to_byte(self) -> u8 {
        match self {
            Self::Lock => 1,
            Self::CtrlAltDel => 2,
        }
    }

    pub(crate) fn from_byte(byte: u8) -> Result<Self, Error> {
        match byte {
            1 => Ok(Self::Lock),
            2 => Ok(Self::CtrlAltDel),
            _ => Err(Error::Invalid("special keys")),
        }
    }
}

/// How long the host needed for one frame, in microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostTimes {
    pub number: u32,
    /// From being shown until the host had the picture.
    pub capture: u32,
    /// From then until it was ready to be sent.
    pub encode: u32,
}

/// The operating system of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct System {
    /// One of the kinds below, or one that only newer versions know.
    pub kind: u16,
    /// Such as "Windows 11".
    pub name: String,
}

impl System {
    pub const WINDOWS: u16 = 1;
    pub const LINUX: u16 = 2;
    pub const MACOS: u16 = 3;
}

/// How the host is doing. Only for people to look at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Numbers {
    pub stream: u16,
    /// The most that the video may use now, in bits per second.
    pub limit: u32,
    /// Packets since the connection began, and how many of them were lost.
    pub sent: u64,
    pub lost: u64,
    /// For every frame since the last time.
    pub frames: Vec<HostTimes>,
}

/// What the mouse pointer looks like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pointer {
    pub width: u16,
    pub height: u16,
    /// The point in the picture that clicks.
    pub hot: (u16, u16),
    /// Red, green, blue and opacity of every pixel, row by row. The colours are not
    /// multiplied with the opacity.
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// The first message in both directions.
    Hello {
        version: Version,
        capabilities: Vec<Capability>,
    },
    /// The connection ends, for a reason that can be shown to the user.
    Refused { reason: String },
    /// Asks for a `Pong` at once, to compare the clocks. All times are microseconds on
    /// the clock of the side that writes them.
    Ping { sent: u64 },
    /// Repeats the time from the `Ping`, and says when it came and when this left.
    Pong {
        sent: u64,
        received: u64,
        replied: u64,
    },
    /// A client asks for video.
    Start { mode: Mode },
    /// The host sends video from now on. Comes again if the screen gets another size, and the
    /// frames go on counting then.
    Started {
        stream: u16,
        codec: Capability,
        mode: Mode,
    },
    /// The picture has stopped changing, and this was its last frame. Without this, a
    /// client could not know that a lost frame ever existed.
    Newest { stream: u16, number: u32 },
    /// The client cannot go on without a new keyframe. `number` is the newest frame it
    /// knows of: a keyframe after that one is already on its way.
    Recover { stream: u16, number: u32 },
    /// What people call the host.
    About { name: String },
    /// Comes regularly while video runs.
    Numbers(Numbers),
    /// The client cannot show every picture, and only wants one of this many. The host
    /// answers with the same message, which says what it does from now on.
    Rate { stream: u16, every: u16 },
    /// The mouse pointer looks different now. `None` if the host does not know how, and
    /// then the client shows an ordinary one.
    Pointer(Option<Pointer>),
    /// Whether a program on the host holds the mouse now, as games do to look around. The
    /// client then sends movement instead of places, and shows no pointer.
    Held(bool),
    /// Windows shows something that the host can neither show nor control, or not any more.
    Covered(Option<Cover>),
    /// The client wants the screen in another size from now on. Only for hosts with
    /// [`Capability::RESIZE`], and only the newest one counts. `Started` comes again when the
    /// size changes, and may name another size, if the host does not have this one. Nothing
    /// comes if the size stays the same.
    Resize { mode: Mode },
    /// The client wants this once. Only for hosts with [`Capability::INPUT`] and what
    /// [`Special::needs`] says. Others ignore it, and nothing comes back.
    Special(Special),
    /// The first message in both directions while pairing, which has a protocol of its own.
    /// What people call the sender, and its share of the exchange with the code.
    Pair { name: String, share: [u8; 32] },
    /// Shows that the sender knows the code. The client begins.
    Proof([u8; 32]),
    /// From the host, only for people to see.
    System(System),
    /// The client wants the video to use no more than this many bits per second, or whatever the
    /// host allows, if it is 0. Only for hosts with [`Capability::LIMIT`]. It can come before
    /// `Start` and at any time after it, and only the newest one counts. The host can stay below.
    Limit { bits: u32 },
    /// A type that this version does not know. To be skipped.
    Unknown(u16),
}

impl Mode {
    pub(crate) fn to_bytes(self) -> impl Iterator<Item = u8> {
        [self.width, self.height, self.refresh_hz]
            .into_iter()
            .flat_map(u16::to_be_bytes)
    }

    pub(crate) fn read(body: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(Self {
            width: body.u16()?,
            height: body.u16()?,
            refresh_hz: body.u16()?,
        })
    }
}

impl Pointer {
    /// Makes one from red, green, blue and opacity of every pixel. A very large one gets
    /// smaller. `None` if nothing of it can be seen, or if the size is not the picture's.
    pub fn shrunk(rgba: &[u8], (width, height): (u32, u32), hot: (i32, i32)) -> Option<Self> {
        let (pixels, _) = rgba.as_chunks::<4>();
        let fits = pixels.len() as u64 == u64::from(width) * u64::from(height);
        if !fits || pixels.iter().all(|pixel| pixel[3] == 0) {
            return None;
        }
        let step = width.max(height).div_ceil(MAX_POINTER.into()).max(1);
        let (w, h) = (width.div_ceil(step), height.div_ceil(step));
        let row = |y: u32| (0..w).map(move |x| (y * step * width + x * step) as usize);
        let all = (0..h).flat_map(row);
        let inside = |v: i32, side: u32| (v.max(0) as u32 / step).min(side - 1) as u16;
        Some(Self {
            width: w as u16,
            height: h as u16,
            hot: (inside(hot.0, w), inside(hot.1, h)),
            pixels: all.flat_map(|at| pixels[at]).collect(),
        })
    }

    fn check(&self) -> Result<(), Error> {
        let (width, height) = (self.width, self.height);
        if width > MAX_POINTER || height > MAX_POINTER {
            return Err(Error::TooLarge("pointer"));
        }
        let inside = self.hot.0 < width && self.hot.1 < height;
        if !inside || self.pixels.len() != Self::len(width, height) {
            return Err(Error::Invalid("pointer"));
        }
        Ok(())
    }

    fn len(width: u16, height: u16) -> usize {
        usize::from(width) * usize::from(height) * 4
    }

    /// A pointer without a size is an unknown one.
    fn read(body: &mut Reader<'_>) -> Result<Option<Self>, Error> {
        let (width, height) = (body.u16()?, body.u16()?);
        if (width, height) == (0, 0) {
            return Ok(None);
        }
        if width > MAX_POINTER || height > MAX_POINTER {
            return Err(Error::TooLarge("pointer"));
        }
        let pointer = Self {
            width,
            height,
            hot: (body.u16()?, body.u16()?),
            pixels: body.bytes(Self::len(width, height))?.to_vec(),
        };
        pointer.check()?;
        Ok(Some(pointer))
    }
}

fn write_text(text: &str, body: &mut Vec<u8>) -> Result<(), Error> {
    if text.len() > MAX_TEXT {
        return Err(Error::TooLarge("text"));
    }
    body.extend((text.len() as u16).to_be_bytes());
    body.extend(text.as_bytes());
    Ok(())
}

fn read_text(body: &mut Reader<'_>) -> Result<String, Error> {
    let len = body.u16()?.into();
    if len > MAX_TEXT {
        return Err(Error::TooLarge("text"));
    }
    let text = str::from_utf8(body.bytes(len)?).map_err(|_| Error::Invalid("text"))?;
    Ok(text.into())
}

impl Message {
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        let kind = match self {
            Self::Hello {
                version,
                capabilities,
            } => {
                if capabilities.len() > MAX_CAPABILITIES {
                    return Err(Error::TooLarge("number of capabilities"));
                }
                let numbers = [version.major, version.minor, capabilities.len() as u16];
                let all = numbers.into_iter().chain(capabilities.iter().map(|c| c.0));
                all.for_each(|number| body.extend(number.to_be_bytes()));
                HELLO
            }
            Self::Refused { reason } => {
                write_text(reason, &mut body)?;
                REFUSED
            }
            Self::Ping { sent } => {
                body.extend(sent.to_be_bytes());
                PING
            }
            Self::Pong {
                sent,
                received,
                replied,
            } => {
                for time in [sent, received, replied] {
                    body.extend(time.to_be_bytes());
                }
                PONG
            }
            Self::Start { mode } => {
                body.extend(mode.to_bytes());
                START
            }
            Self::Started {
                stream,
                codec,
                mode,
            } => {
                body.extend(stream.to_be_bytes());
                body.extend(codec.0.to_be_bytes());
                body.extend(mode.to_bytes());
                STARTED
            }
            Self::Newest { stream, number } | Self::Recover { stream, number } => {
                body.extend(stream.to_be_bytes());
                body.extend(number.to_be_bytes());
                if matches!(self, Self::Newest { .. }) {
                    NEWEST
                } else {
                    RECOVER
                }
            }
            Self::System(system) => {
                body.extend(system.kind.to_be_bytes());
                write_text(&system.name, &mut body)?;
                SYSTEM
            }
            Self::About { name } => {
                write_text(name, &mut body)?;
                ABOUT
            }
            Self::Numbers(numbers) => {
                if numbers.frames.len() > MAX_TIMES {
                    return Err(Error::TooLarge("number of times"));
                }
                body.extend(numbers.stream.to_be_bytes());
                body.extend(numbers.limit.to_be_bytes());
                body.extend(numbers.sent.to_be_bytes());
                body.extend(numbers.lost.to_be_bytes());
                body.extend((numbers.frames.len() as u16).to_be_bytes());
                let frames = numbers.frames.iter();
                let all = frames.flat_map(|f| [f.number, f.capture, f.encode]);
                all.for_each(|number| body.extend(number.to_be_bytes()));
                NUMBERS
            }
            Self::Rate { stream, every } => {
                body.extend(stream.to_be_bytes());
                body.extend(every.to_be_bytes());
                RATE
            }
            Self::Pointer(None) => {
                body.extend([0; 4]);
                POINTER
            }
            Self::Pointer(Some(pointer)) => {
                pointer.check()?;
                let (x, y) = pointer.hot;
                let numbers = [pointer.width, pointer.height, x, y];
                body.extend(numbers.into_iter().flat_map(u16::to_be_bytes));
                body.extend(&pointer.pixels);
                POINTER
            }
            Self::Held(held) => {
                body.push((*held).into());
                HELD
            }
            Self::Covered(cover) => {
                body.push(Cover::to_byte(*cover));
                COVERED
            }
            Self::Limit { bits } => {
                body.extend(bits.to_be_bytes());
                LIMIT
            }
            Self::Resize { mode } => {
                body.extend(mode.to_bytes());
                RESIZE
            }
            Self::Special(special) => {
                body.push(special.to_byte());
                SPECIAL
            }
            Self::Pair { name, share } => {
                write_text(name, &mut body)?;
                body.extend(share);
                PAIR
            }
            Self::Proof(proof) => {
                body.extend(proof);
                PROOF
            }
            Self::Unknown(_) => return Err(Error::Invalid("message type")),
        };
        let mut message = Vec::with_capacity(HEADER_LEN + body.len());
        message.extend(kind.to_be_bytes());
        message.extend((body.len() as u32).to_be_bytes());
        message.append(&mut body);
        Ok(message)
    }

    /// Reads the first message in `stream` and returns it with its size in bytes.
    /// `None` means that the rest of it has not arrived yet.
    pub fn parse(stream: &[u8]) -> Result<Option<(Self, usize)>, Error> {
        let mut reader = Reader(stream);
        let (Ok(kind), Ok(len)) = (reader.u16(), reader.u32()) else {
            return Ok(None);
        };
        let len = len as usize;
        if len > MAX_BODY {
            return Err(Error::TooLarge("message"));
        }
        let Ok(body) = reader.bytes(len) else {
            return Ok(None);
        };
        let mut body = Reader(body);
        let message = match kind {
            HELLO => {
                let version = Version {
                    major: body.u16()?,
                    minor: body.u16()?,
                };
                let count = body.u16()?.into();
                if count > MAX_CAPABILITIES {
                    return Err(Error::TooLarge("number of capabilities"));
                }
                let capabilities = (0..count).map(|_| body.u16().map(Capability));
                Self::Hello {
                    version,
                    capabilities: capabilities.collect::<Result<_, _>>()?,
                }
            }
            REFUSED => Self::Refused {
                reason: read_text(&mut body)?,
            },
            PING => Self::Ping { sent: body.u64()? },
            PONG => Self::Pong {
                sent: body.u64()?,
                received: body.u64()?,
                replied: body.u64()?,
            },
            START => Self::Start {
                mode: Mode::read(&mut body)?,
            },
            STARTED => Self::Started {
                stream: body.u16()?,
                codec: Capability(body.u16()?),
                mode: Mode::read(&mut body)?,
            },
            NEWEST => Self::Newest {
                stream: body.u16()?,
                number: body.u32()?,
            },
            RECOVER => Self::Recover {
                stream: body.u16()?,
                number: body.u32()?,
            },
            SYSTEM => Self::System(System {
                kind: body.u16()?,
                name: read_text(&mut body)?,
            }),
            ABOUT => Self::About {
                name: read_text(&mut body)?,
            },
            NUMBERS => {
                let (stream, limit) = (body.u16()?, body.u32()?);
                let (sent, lost) = (body.u64()?, body.u64()?);
                let count = body.u16()?.into();
                if count > MAX_TIMES {
                    return Err(Error::TooLarge("number of times"));
                }
                let frames = (0..count).map(|_| {
                    Ok(HostTimes {
                        number: body.u32()?,
                        capture: body.u32()?,
                        encode: body.u32()?,
                    })
                });
                Self::Numbers(Numbers {
                    stream,
                    limit,
                    sent,
                    lost,
                    frames: frames.collect::<Result<_, Error>>()?,
                })
            }
            RATE => Self::Rate {
                stream: body.u16()?,
                every: body.u16()?,
            },
            POINTER => Self::Pointer(Pointer::read(&mut body)?),
            HELD => match body.u8()? {
                0 => Self::Held(false),
                1 => Self::Held(true),
                _ => return Err(Error::Invalid("state of the mouse")),
            },
            COVERED => Self::Covered(Cover::from_byte(body.u8()?)?),
            RESIZE => Self::Resize {
                mode: Mode::read(&mut body)?,
            },
            SPECIAL => Self::Special(Special::from_byte(body.u8()?)?),
            PAIR => Self::Pair {
                name: read_text(&mut body)?,
                share: body.array()?,
            },
            PROOF => Self::Proof(body.array()?),
            LIMIT => Self::Limit { bits: body.u32()? },
            other => Self::Unknown(other),
        };
        Ok(Some((message, HEADER_LEN + len)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_pointer_is_none() {
        assert_eq!(Pointer::shrunk(&[0; 16], (2, 2), (0, 0)), None);
    }

    #[test]
    fn a_pointer_of_the_wrong_size_is_none() {
        for size in [(4, 4), (1, 1), (0, 4), (u32::MAX, u32::MAX)] {
            assert_eq!(Pointer::shrunk(&[200; 16], size, (0, 0)), None);
        }
    }

    #[test]
    fn large_pointers_become_smaller_and_stay_valid() {
        for size in [(24, 24), (127, 127), (128, 128), (300, 7), (1024, 1024)] {
            let pixels = vec![200; (size.0 * size.1 * 4) as usize];
            for hot in [(0, 0), (-5, 3), (5000, 5000)] {
                let pointer = Pointer::shrunk(&pixels, size, hot).unwrap();
                let message = Message::Pointer(Some(pointer));
                assert!(message.to_bytes().is_ok(), "{size:?} {hot:?}");
            }
        }
    }
}
