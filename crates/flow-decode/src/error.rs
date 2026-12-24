use std::fmt;

use ash::vk;

#[derive(Debug)]
pub enum Error {
    /// What was tried, and FFmpeg's error number.
    Ffmpeg(&'static str, i32),
    /// What was tried, and the graphics driver's answer.
    Vulkan(&'static str, vk::Result),
    /// Something that this computer does not have.
    Missing(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ffmpeg(what, code) => write!(f, "{what}: FFmpeg error {code}"),
            Self::Vulkan(what, result) => write!(f, "{what}: {result}"),
            Self::Missing(what) => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for Error {}

/// Turns FFmpeg's negative numbers into errors.
pub fn check(what: &'static str, code: i32) -> Result<i32, Error> {
    if code < 0 {
        Err(Error::Ffmpeg(what, code))
    } else {
        Ok(code)
    }
}

/// Names what the graphics driver refused.
pub trait Context<T> {
    fn context(self, what: &'static str) -> Result<T, Error>;
}

impl<T> Context<T> for Result<T, vk::Result> {
    fn context(self, what: &'static str) -> Result<T, Error> {
        self.map_err(|e| Error::Vulkan(what, e))
    }
}
