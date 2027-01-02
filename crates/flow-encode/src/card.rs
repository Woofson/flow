//! The encoder that fits the graphics card.

use std::fmt;

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
#[cfg(target_os = "linux")]
use flow_platform_linux::graphics::{Card, Maker};
#[cfg(windows)]
use flow_platform_windows::gpu::{Gpu, Maker};

use crate::nvidia::{self, NvencEncoder};
// What encodes on cards that are not from NVIDIA.
#[cfg(windows)]
use crate::amf::{self as other, AmfEncoder as OtherEncoder};
#[cfg(target_os = "linux")]
use crate::vaapi::{self as other, VaapiEncoder as OtherEncoder};

/// It belongs to the thread that created it.
#[allow(
    clippy::large_enum_variant,
    reason = "there is one, and it stays where it is"
)]
pub enum CardEncoder {
    Nvenc(NvencEncoder),
    Other(OtherEncoder),
}

#[derive(Debug)]
pub enum Error {
    Nvenc(nvidia::Error),
    Other(other::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nvenc(e) => e.fmt(f),
            Self::Other(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<nvidia::Error> for Error {
    fn from(e: nvidia::Error) -> Self {
        Self::Nvenc(e)
    }
}

impl From<other::Error> for Error {
    fn from(e: other::Error) -> Self {
        Self::Other(e)
    }
}

impl CardEncoder {
    /// `card` has to be the one that holds the images.
    #[cfg(target_os = "linux")]
    pub fn new(card: &Card, config: EncoderConfig) -> Result<Self, Error> {
        Ok(match card.maker {
            Maker::Nvidia => Self::Nvenc(NvencEncoder::new(config)?),
            _ => Self::Other(OtherEncoder::new(&card.path, config)?),
        })
    }

    /// `gpu` has to be the one that the images belong to.
    #[cfg(windows)]
    pub fn new(gpu: &Gpu, config: EncoderConfig) -> Result<Self, Error> {
        Ok(match gpu.maker() {
            Maker::Amd => Self::Other(OtherEncoder::new(gpu, config)?),
            _ => Self::Nvenc(NvencEncoder::new(gpu, config)?),
        })
    }

    /// The same for another size. After an error, a new encoder is needed.
    #[cfg(target_os = "linux")]
    pub fn resize(self, config: EncoderConfig) -> Result<Self, Error> {
        Ok(match self {
            Self::Nvenc(encoder) => Self::Nvenc(encoder.resize(config)?),
            Self::Other(encoder) => Self::Other(encoder.resize(config)?),
        })
    }

    /// For the log.
    pub fn name(&self) -> String {
        match self {
            Self::Nvenc(_) => "NVENC".into(),
            Self::Other(encoder) => encoder.name(),
        }
    }
}

impl Encoder for CardEncoder {
    type Image = <NvencEncoder as Encoder>::Image;
    type Error = Error;

    fn encode(&mut self, image: &Self::Image, force_key: bool) -> Result<Encoded<'_>, Error> {
        Ok(match self {
            Self::Nvenc(encoder) => encoder.encode(image, force_key)?,
            Self::Other(encoder) => encoder.encode(image, force_key)?,
        })
    }

    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Error> {
        Ok(match self {
            Self::Nvenc(encoder) => encoder.repeat(force_key)?,
            Self::Other(encoder) => encoder.repeat(force_key)?,
        })
    }

    fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Error> {
        match self {
            Self::Nvenc(encoder) => encoder.set_bitrate(bits_per_second)?,
            Self::Other(encoder) => encoder.set_bitrate(bits_per_second)?,
        }
        Ok(())
    }
}
