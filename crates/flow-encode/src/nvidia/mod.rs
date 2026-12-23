//! NVENC on Linux, fed with DMA-BUF images.
//!
//! CUDA cannot read the captured buffers directly, so each image takes two
//! copies, both on the GPU: OpenGL copies it into a plain texture, and CUDA
//! copies that into linear memory for NVENC. See `docs/adr/0001`.
//!
//! The driver libraries are loaded when an encoder is created. Programs that use
//! this crate therefore start on machines without an NVIDIA card too.

mod cuda;
#[allow(warnings, clippy::all, clippy::undocumented_unsafe_blocks)]
#[rustfmt::skip]
mod ffi;
mod gl;
mod session;

use std::{fmt, sync::Arc, time::Instant};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_linux::capture::DmaBuf;

/// `DRM_FORMAT_XRGB8888`, spelled `XR24`.
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

#[derive(Debug)]
pub enum Error {
    /// A driver library or a function in it is missing.
    Missing(String),
    /// The NVIDIA driver is too old for the encoder interface we use.
    OldDriver,
    Egl(&'static str, i32),
    OpenGl(&'static str, u32),
    Cuda(&'static str, String),
    Nvenc(&'static str, String),
    /// The image does not fit the encoder's settings.
    WrongImage(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(what) => write!(f, "NVIDIA driver part missing: {what}"),
            Self::OldDriver => f.write_str("NVENC needs NVIDIA driver 550 or newer"),
            Self::Egl(what, code) => write!(f, "EGL could not {what}: error {code:#x}"),
            Self::OpenGl(what, code) => write!(f, "OpenGL could not {what}: error {code:#x}"),
            Self::Cuda(what, why) => write!(f, "CUDA could not {what}: {why}"),
            Self::Nvenc(what, why) => write!(f, "NVENC could not {what}: {why}"),
            Self::WrongImage(why) => write!(f, "cannot encode this image: {why}"),
        }
    }
}

impl std::error::Error for Error {}

/// A HEVC encoder for one stream. It belongs to the thread that created it.
pub struct NvencEncoder {
    // Dropped from top to bottom: each part uses the ones below it.
    session: session::Session,
    cuda: cuda::Cuda,
    gl: gl::Gl,
    size: (u32, u32),
}

impl NvencEncoder {
    pub fn new(config: EncoderConfig) -> Result<Self, Error> {
        let size = (config.mode.width(), config.mode.height());
        let (gl, cuda_device) = gl::Gl::new(size)?;
        let cuda = cuda::Cuda::new(cuda_device, gl.texture(), size)?;
        let session = session::Session::new(cuda.context(), cuda.memory(), config)?;
        Ok(Self {
            session,
            cuda,
            gl,
            size,
        })
    }
}

impl Encoder for NvencEncoder {
    type Image = Arc<DmaBuf>;
    type Error = Error;

    fn encode(&mut self, image: &Arc<DmaBuf>, force_key: bool) -> Result<Encoded<'_>, Error> {
        if (image.width, image.height) != self.size {
            let (w, h) = (image.width, image.height);
            return Err(Error::WrongImage(format!("its size is {w}x{h}")));
        }
        if image.fourcc != XRGB8888 {
            return Err(Error::WrongImage(format!("format {:#x}", image.fourcc)));
        }
        let start = Instant::now();
        self.gl.copy_from(image)?;
        self.cuda.copy_from_texture()?;
        let copied = Instant::now();
        let (data, key) = self.session.encode(force_key)?;
        Ok(Encoded {
            data,
            key,
            import_time: copied - start,
            encode_time: copied.elapsed(),
        })
    }
}
