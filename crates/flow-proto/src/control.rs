//! Messages on the reliable control stream.
//!
//! Each one is a type (2 bytes), a length (4 bytes) and that many bytes. A newer minor
//! version can add message types, which older programs skip, and add fields at the end
//! of a message, which older programs do not read.

use crate::{Error, read::Reader};

pub const VERSION: Version = Version { major: 0, minor: 1 };
pub const MAX_BODY: usize = 64 * 1024;
pub const MAX_CAPABILITIES: usize = 256;
pub const MAX_TEXT: usize = 1024;

const HEADER_LEN: usize = 6;
const HELLO: u16 = 1;
const REFUSED: u16 = 2;
const PING: u16 = 3;
const PONG: u16 = 4;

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
    /// A type that this version does not know. To be skipped.
    Unknown(u16),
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
                if reason.len() > MAX_TEXT {
                    return Err(Error::TooLarge("text"));
                }
                body.extend((reason.len() as u16).to_be_bytes());
                body.extend(reason.as_bytes());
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
            REFUSED => {
                let len = body.u16()?.into();
                if len > MAX_TEXT {
                    return Err(Error::TooLarge("text"));
                }
                let reason =
                    str::from_utf8(body.bytes(len)?).map_err(|_| Error::Invalid("text"))?;
                Self::Refused {
                    reason: reason.into(),
                }
            }
            PING => Self::Ping { sent: body.u64()? },
            PONG => Self::Pong {
                sent: body.u64()?,
                received: body.u64()?,
                replied: body.u64()?,
            },
            other => Self::Unknown(other),
        };
        Ok(Some((message, HEADER_LEN + len)))
    }
}
