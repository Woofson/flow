//! Feeds NVENC with Direct3D 11 textures.

use std::time::{Duration, Instant};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_windows::gpu::Gpu;
use windows::{Win32::Graphics::Direct3D11::ID3D11Texture2D, core::Interface};

use super::{
    Error,
    ffi::*,
    session::{Input, Session},
};
use crate::input;

/// A HEVC encoder for one stream. It reads images that belong to the `Gpu` it was
/// made with.
pub struct NvencEncoder {
    // Dropped from top to bottom: the session uses the texture.
    session: Session,
    input: input::Input,
}

impl NvencEncoder {
    pub fn new(gpu: &Gpu, config: EncoderConfig) -> Result<Self, Error> {
        let (width, height) = (config.mode.width(), config.mode.height());
        let ours = input::Input::new(gpu, (width, height))?;
        let input = Input {
            device_type: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: gpu.device().as_raw(),
            resource_type: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            resource: ours.texture().as_raw(),
            // Named from the highest byte down: blue is the first byte in memory.
            format: NV_ENC_BUFFER_FORMAT_ARGB,
            width,
            height,
            pitch: 0,
        };
        // SAFETY: both are valid. `Self` drops the texture after the session, and
        // the texture keeps its device alive.
        let session = unsafe { Session::new(input, config) }?;
        Ok(Self {
            session,
            input: ours,
        })
    }
}

impl From<input::Error> for Error {
    fn from(e: input::Error) -> Self {
        match e {
            input::Error::Direct3d(what, why) => Self::Direct3d(what, why),
            input::Error::WrongImage(why) => Self::WrongImage(why),
        }
    }
}

impl Encoder for NvencEncoder {
    type Image = ID3D11Texture2D;
    type Error = Error;

    fn encode(&mut self, image: &ID3D11Texture2D, force_key: bool) -> Result<Encoded<'_>, Error> {
        let start = Instant::now();
        self.input.copy_from(image)?;
        let copied = Instant::now();
        let (data, key) = self.session.encode(force_key)?;
        Ok(Encoded {
            data,
            key,
            import_time: copied - start,
            encode_time: copied.elapsed(),
        })
    }

    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Error> {
        // The last image is still in the encoder's memory.
        let start = Instant::now();
        let (data, key) = self.session.encode(force_key)?;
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
