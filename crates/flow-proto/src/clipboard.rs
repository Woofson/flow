//! Copied text, on a stream of its own, so that a long one never holds up keys or messages.
//! Since version 0.12, and only if both sides have offered it.
//!
//! The client opens the stream and says first whether it wants the texts of the host. Each
//! message is a type (2 bytes), a length (4 bytes) and that many bytes, as on the control
//! stream.

use std::fmt;

use crate::{Error, read::Reader};

/// The longest text, in bytes of UTF-8.
pub const MAX_COPY: usize = 1024 * 1024;

const HEADER_LEN: usize = 6;
const TEXT: u16 = 1;
const TOO_LONG: u16 = 2;
const WANTED: u16 = 3;

/// A text that somebody has copied. It may be a password, so it never gets into a log: when
/// it is written for programmers, only its length is.
#[derive(Clone, PartialEq, Eq)]
pub struct Text(String);

impl Text {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// From the other side, which may say anything.
    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_COPY {
            return Err(Error::TooLarge("copied text"));
        }
        let text = str::from_utf8(bytes).map_err(|_| Error::Invalid("copied text"))?;
        // Windows would only take what comes before the zero.
        if text.is_empty() || text.contains('\0') {
            return Err(Error::Invalid("copied text"));
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Text({} bytes)", self.0.len())
    }
}

/// What somebody has copied, as far as the other side hears of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Copied {
    Text(Text),
    /// A text that is longer than [`MAX_COPY`].
    TooLong,
}

impl Copied {
    /// `None` if there is nothing to copy. A zero ends the text, as on Windows.
    pub fn new(mut text: String) -> Option<Self> {
        if let Some(end) = text.find('\0') {
            text.truncate(end);
        }
        match text.len() {
            0 => None,
            1..=MAX_COPY => Some(Self::Text(Text(text))),
            _ => Some(Self::TooLong),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clip {
    Copied(Copied),
    /// From the client: whether it wants to hear what is copied on the host.
    Wanted(bool),
    /// From a newer version.
    Unknown(u16),
}

fn message(kind: u16, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(HEADER_LEN + body.len());
    message.extend(kind.to_be_bytes());
    message.extend((body.len() as u32).to_be_bytes());
    message.extend(body);
    message
}

impl Clip {
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        Ok(match self {
            Self::Copied(Copied::Text(text)) => message(TEXT, text.0.as_bytes()),
            Self::Copied(Copied::TooLong) => message(TOO_LONG, &[]),
            Self::Wanted(wanted) => message(WANTED, &[u8::from(*wanted)]),
            Self::Unknown(_) => return Err(Error::Invalid("message type")),
        })
    }

    /// Reads the first message, and says how many bytes it has. `None` if more has to come.
    pub fn parse(data: &[u8]) -> Result<Option<(Self, usize)>, Error> {
        let mut reader = Reader(data);
        let (Ok(kind), Ok(len)) = (reader.u16(), reader.u32()) else {
            return Ok(None);
        };
        let len = len as usize;
        if len > MAX_COPY {
            return Err(Error::TooLarge("copied text"));
        }
        let Ok(body) = reader.bytes(len) else {
            return Ok(None);
        };
        let clip = match kind {
            TEXT => Self::Copied(Copied::Text(Text::read(body)?)),
            TOO_LONG => Self::Copied(Copied::TooLong),
            WANTED => match Reader(body).u8()? {
                0 => Self::Wanted(false),
                1 => Self::Wanted(true),
                _ => return Err(Error::Invalid("yes or no")),
            },
            kind => Self::Unknown(kind),
        };
        Ok(Some((clip, HEADER_LEN + len)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_has_a_limit_and_an_end() {
        let fits = "ø".repeat(MAX_COPY / 2);
        assert!(matches!(
            Copied::new(fits.clone()),
            Some(Copied::Text(text)) if text.as_str() == fits
        ));
        assert_eq!(Copied::new(fits + "a"), Some(Copied::TooLong));
        assert_eq!(Copied::new(String::new()), None);
        assert_eq!(Copied::new("\0hidden".into()), None);
        let cut = Copied::new("seen\0hidden".into());
        assert!(matches!(cut, Some(Copied::Text(text)) if text.as_str() == "seen"));
    }

    #[test]
    fn a_text_never_gets_into_a_log() {
        let secret = Clip::Copied(Copied::new("hunter2".into()).unwrap());
        let written = format!("{secret:?}");
        assert!(written.contains("7 bytes") && !written.contains("hunter"));
    }

    #[test]
    fn what_does_not_belong_in_a_text_is_refused() {
        for body in [&[][..], b"a\0b", &[0xff, 0xfe]] {
            assert!(Clip::parse(&message(TEXT, body)).is_err());
        }
        // Before anything of it is there, and so before it takes any memory.
        let mut huge = TEXT.to_be_bytes().to_vec();
        huge.extend((MAX_COPY as u32 + 1).to_be_bytes());
        assert!(Clip::parse(&huge).is_err());
        assert_eq!(
            Clip::parse(&message(99, b"new")),
            Ok(Some((Clip::Unknown(99), 9)))
        );
    }
}
