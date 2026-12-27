//! What the client does with its mouse and keyboard.
//!
//! Keys, buttons and the wheel go over a reliable stream of their own, with the same
//! frame around them as control messages: a type (2 bytes), a length (4 bytes) and that
//! many bytes. Movement goes in datagrams, because only the newest one matters.
//!
//! A lost datagram must not lose movement, and a click must not land where the pointer
//! was before. So movement is sent as a place or as the sum of all movement so far, and
//! buttons and the wheel repeat the newest one.

use crate::{Error, read::Reader};

/// The first byte of a movement datagram.
pub const KIND: u8 = 2;
/// The longest message. Much more than any that exists now.
pub const MAX_BODY: usize = 256;
/// One step of an ordinary mouse wheel.
pub const WHEEL_STEP: i16 = 120;
/// `At::Moved` counts in parts of a pixel this small.
pub const PARTS: i32 = 256;

const HEADER_LEN: usize = 6;
const KEY: u16 = 1;
const BUTTON: u16 = 2;
const WHEEL: u16 = 3;
const RELEASE_ALL: u16 = 4;
const PLACE: u8 = 1;
const MOVED: u8 = 2;

/// Where the mouse is, or how far it has gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    /// A place on the picture: 0 is the left or upper edge, 65535 the other one.
    Place { x: u16, y: u16 },
    /// The sum of all movement since the session began, in 1/256 of a pixel. It wraps
    /// around. For games, which want movement and not a place.
    Moved { x: i32, y: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motion {
    /// Counts up with every change and wraps around. Older ones than the newest are late.
    pub number: u32,
    pub at: At,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// `code` is the number that Linux gives the key. It means a place on the keyboard,
    /// and the host decides which letter that is.
    Key { code: u16, down: bool },
    Button {
        button: Button,
        down: bool,
        motion: Motion,
    },
    /// 120 is one step of an ordinary wheel, to the right or down.
    Wheel { x: i16, y: i16, motion: Motion },
    /// The client has lost its keyboard or mouse, so nothing is held any more.
    ReleaseAll,
    /// A type that this version does not know. To be skipped.
    Unknown(u16),
}

impl Button {
    const ALL: [Self; 5] = [
        Self::Left,
        Self::Right,
        Self::Middle,
        Self::Back,
        Self::Forward,
    ];

    fn read(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let number = usize::from(reader.u8()?);
        let button = number.checked_sub(1).and_then(|n| Self::ALL.get(n));
        button.copied().ok_or(Error::Invalid("mouse button"))
    }
}

fn read_down(reader: &mut Reader<'_>) -> Result<bool, Error> {
    match reader.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::Invalid("state of a key")),
    }
}

impl Motion {
    fn write(&self, body: &mut Vec<u8>) {
        body.extend(self.number.to_be_bytes());
        match self.at {
            At::Place { x, y } => {
                body.push(PLACE);
                body.extend([x, y].into_iter().flat_map(u16::to_be_bytes));
            }
            At::Moved { x, y } => {
                body.push(MOVED);
                body.extend([x, y].into_iter().flat_map(i32::to_be_bytes));
            }
        }
    }

    fn read(reader: &mut Reader<'_>) -> Result<Self, Error> {
        let number = reader.u32()?;
        let at = match reader.u8()? {
            PLACE => At::Place {
                x: reader.u16()?,
                y: reader.u16()?,
            },
            MOVED => At::Moved {
                x: reader.u32()?.cast_signed(),
                y: reader.u32()?.cast_signed(),
            },
            _ => return Err(Error::Invalid("kind of movement")),
        };
        Ok(Self { number, at })
    }

    pub fn to_datagram(&self) -> Vec<u8> {
        let mut datagram = vec![KIND];
        self.write(&mut datagram);
        datagram
    }

    pub fn from_datagram(datagram: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader(datagram);
        if reader.u8()? != KIND {
            return Err(Error::Invalid("datagram kind"));
        }
        Self::read(&mut reader)
    }
}

impl Input {
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut body = Vec::new();
        let kind = match self {
            Self::Key { code, down } => {
                body.extend(code.to_be_bytes());
                body.push((*down).into());
                KEY
            }
            Self::Button {
                button,
                down,
                motion,
            } => {
                body.extend([*button as u8 + 1, (*down).into()]);
                motion.write(&mut body);
                BUTTON
            }
            Self::Wheel { x, y, motion } => {
                body.extend([*x, *y].into_iter().flat_map(i16::to_be_bytes));
                motion.write(&mut body);
                WHEEL
            }
            Self::ReleaseAll => RELEASE_ALL,
            Self::Unknown(_) => return Err(Error::Invalid("input type")),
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
            return Err(Error::TooLarge("input message"));
        }
        let Ok(body) = reader.bytes(len) else {
            return Ok(None);
        };
        let mut body = Reader(body);
        let input = match kind {
            KEY => Self::Key {
                code: body.u16()?,
                down: read_down(&mut body)?,
            },
            BUTTON => Self::Button {
                button: Button::read(&mut body)?,
                down: read_down(&mut body)?,
                motion: Motion::read(&mut body)?,
            },
            WHEEL => Self::Wheel {
                x: body.u16()?.cast_signed(),
                y: body.u16()?.cast_signed(),
                motion: Motion::read(&mut body)?,
            },
            RELEASE_ALL => Self::ReleaseAll,
            other => Self::Unknown(other),
        };
        Ok(Some((input, HEADER_LEN + len)))
    }
}
