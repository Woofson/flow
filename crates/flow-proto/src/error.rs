use std::fmt;

/// Why bytes were refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The data ends before the message does.
    TooShort,
    /// A length or count is above its limit. Names the field.
    TooLarge(&'static str),
    /// A field has a value that makes no sense. Names the field.
    Invalid(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "the data is too short"),
            Self::TooLarge(what) => write!(f, "{what} is too large"),
            Self::Invalid(what) => write!(f, "{what} is not valid"),
        }
    }
}

impl std::error::Error for Error {}
