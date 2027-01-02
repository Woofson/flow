//! The encoder that fits the graphics card.

use std::{fmt, sync::Arc};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_linux::{
    capture::DmaBuf,
    graphics::{Card, Maker},
};

use crate::{
    nvidia::{self, NvencEncoder},
    vaapi::{self, VaapiEncoder},
};

/// It belongs to the thread that created it.
#[allow(
    clippy::large_enum_variant,
    reason = "there is one, and it stays where it is"
)]
pub enum CardEncoder {
    Nvenc(NvencEncoder),
    Vaapi(VaapiEncoder),
}

#[derive(Debug)]
pub enum Error {
    Nvenc(nvidia::Error),
    Vaapi(vaapi::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nvenc(e) => e.fmt(f),
            Self::Vaapi(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<nvidia::Error> for Error {
    fn from(e: nvidia::Error) -> Self {
        Self::Nvenc(e)
    }
}

impl From<vaapi::Error> for Error {
    fn from(e: vaapi::Error) -> Self {
        Self::Vaapi(e)
    }
}

impl CardEncoder {
    /// `card` has to be the one that holds the images.
    pub fn new(card: &Card, config: EncoderConfig) -> Result<Self, Error> {
        Ok(match card.maker {
            Maker::Nvidia => Self::Nvenc(NvencEncoder::new(config)?),
            _ => Self::Vaapi(VaapiEncoder::new(&card.path, config)?),
        })
    }

    /// The same for another size. After an error, a new encoder is needed.
    pub fn resize(self, config: EncoderConfig) -> Result<Self, Error> {
        Ok(match self {
            Self::Nvenc(encoder) => Self::Nvenc(encoder.resize(config)?),
            Self::Vaapi(encoder) => Self::Vaapi(encoder.resize(config)?),
        })
    }

    /// For the log.
    pub fn name(&self) -> String {
        match self {
            Self::Nvenc(_) => "NVENC".into(),
            Self::Vaapi(encoder) => format!("VA-API: {}", encoder.driver()),
        }
    }
}

impl Encoder for CardEncoder {
    type Image = Arc<DmaBuf>;
    type Error = Error;

    fn encode(&mut self, image: &Arc<DmaBuf>, force_key: bool) -> Result<Encoded<'_>, Error> {
        Ok(match self {
            Self::Nvenc(encoder) => encoder.encode(image, force_key)?,
            Self::Vaapi(encoder) => encoder.encode(image, force_key)?,
        })
    }

    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Error> {
        Ok(match self {
            Self::Nvenc(encoder) => encoder.repeat(force_key)?,
            Self::Vaapi(encoder) => encoder.repeat(force_key)?,
        })
    }

    fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Error> {
        match self {
            Self::Nvenc(encoder) => encoder.set_bitrate(bits_per_second)?,
            Self::Vaapi(encoder) => encoder.set_bitrate(bits_per_second)?,
        }
        Ok(())
    }
}
