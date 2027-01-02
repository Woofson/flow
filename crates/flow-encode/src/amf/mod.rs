//! AMF, which encodes on AMD cards on Windows.
//!
//! The library comes with AMD's driver and is loaded when an encoder is created, so programs
//! that use this crate start without it.

#[allow(warnings, clippy::all, clippy::undocumented_unsafe_blocks)]
#[rustfmt::skip]
mod ffi;
mod session;

use std::{
    fmt,
    time::{Duration, Instant},
};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_windows::gpu::Gpu;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use crate::input::{self, Input};
use session::Session;

#[derive(Debug)]
pub enum Error {
    /// The library of the driver or a function in it is missing.
    Missing(String),
    Direct3d(&'static str, String),
    /// What we wanted, and AMD's number for the error.
    Driver(String, u32),
    /// The encoder did not answer in time.
    TimedOut,
    /// The image does not fit the encoder's settings.
    WrongImage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(what) => write!(f, "AMD driver part missing: {what}"),
            Self::Direct3d(what, why) => write!(f, "Direct3D could not {what}: {why}"),
            Self::Driver(what, code) => write!(f, "AMF could not {what}: error {code}"),
            Self::TimedOut => f.write_str("AMF did not finish a picture in time"),
            Self::WrongImage(why) => write!(f, "cannot encode this image: {why}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<input::Error> for Error {
    fn from(e: input::Error) -> Self {
        match e {
            input::Error::Direct3d(what, why) => Self::Direct3d(what, why),
            input::Error::WrongImage(why) => Self::WrongImage(why),
        }
    }
}

/// A HEVC encoder for one stream. It reads images that belong to the `Gpu` it was made with.
pub struct AmfEncoder {
    // Dropped from top to bottom: the session uses the texture.
    session: Session,
    input: Input,
}

impl AmfEncoder {
    pub fn new(gpu: &Gpu, config: EncoderConfig) -> Result<Self, Error> {
        let input = Input::new(gpu, (config.mode.width(), config.mode.height()))?;
        let session = Session::new(gpu.device(), config)?;
        Ok(Self { session, input })
    }

    /// For the log.
    pub fn name(&self) -> String {
        let (major, minor, release) = self.session.version();
        format!("AMF {major}.{minor}.{release}")
    }

    fn encode_input(&mut self, force_key: bool) -> Result<(&[u8], bool), Error> {
        self.session.encode(self.input.texture(), force_key)
    }
}

impl Encoder for AmfEncoder {
    type Image = ID3D11Texture2D;
    type Error = Error;

    fn encode(&mut self, image: &ID3D11Texture2D, force_key: bool) -> Result<Encoded<'_>, Error> {
        let start = Instant::now();
        self.input.copy_from(image)?;
        let copied = Instant::now();
        let (data, key) = self.encode_input(force_key)?;
        Ok(Encoded {
            data,
            key,
            import_time: copied - start,
            encode_time: copied.elapsed(),
        })
    }

    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Error> {
        // The last image is still in our texture.
        let start = Instant::now();
        let (data, key) = self.encode_input(force_key)?;
        Ok(Encoded {
            data,
            key,
            import_time: Duration::ZERO,
            encode_time: start.elapsed(),
        })
    }

    fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Error> {
        self.session.set_bitrate(bits_per_second)
    }
}
