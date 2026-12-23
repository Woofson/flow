//! What a video encoder must provide.

use std::time::Duration;

use crate::display::DisplayMode;

#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    pub mode: DisplayMode,
    pub bits_per_second: u32,
}

/// One encoded frame. The data is valid until the next call to the encoder.
#[derive(Clone, Copy, Debug)]
pub struct Encoded<'a> {
    pub data: &'a [u8],
    /// Can be decoded without any earlier frame.
    pub key: bool,
    /// Time to bring the image into the encoder's memory, on the GPU.
    pub import_time: Duration,
    pub encode_time: Duration,
}

/// Turns images in GPU memory into video, one frame in and one frame out.
///
/// Every image is encoded at once: nothing is held back for later frames. After
/// an error the encoder must not be used again.
pub trait Encoder {
    /// A handle to an image in GPU memory.
    type Image;
    type Error: std::error::Error;

    /// Encodes an image. The first frame is always a key frame; later ones are
    /// only if `force_key` asks for it.
    fn encode(&mut self, image: &Self::Image, force_key: bool) -> Result<Encoded<'_>, Self::Error>;

    /// Encodes the last image once more, which needs no new image. Only allowed after
    /// `encode`.
    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Self::Error>;

    /// Changes the bitrate from the next frame on, without a new keyframe.
    fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), Self::Error>;
}
