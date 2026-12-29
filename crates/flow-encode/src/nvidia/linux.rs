//! Feeds NVENC with DMA-BUF images.
//!
//! CUDA cannot read the captured buffers directly, so each image takes two
//! copies, both on the GPU: OpenGL copies it into a plain texture, and CUDA
//! copies that into linear memory for NVENC. See `docs/adr/0001`.

use std::{
    ffi::c_void,
    sync::Arc,
    time::{Duration, Instant},
};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_linux::capture::DmaBuf;

use super::{
    Error,
    cuda::Cuda,
    ffi::*,
    gl::Gl,
    session::{Input, Session},
};

/// `DRM_FORMAT_XRGB8888`, spelled `XR24`.
const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");

/// A HEVC encoder for one stream. It belongs to the thread that created it.
pub struct NvencEncoder {
    // Dropped from top to bottom: each part uses the ones below it.
    session: Session,
    cuda: Cuda,
    gl: Gl,
    size: (u32, u32),
}

impl NvencEncoder {
    pub fn new(config: EncoderConfig) -> Result<Self, Error> {
        let size = (config.mode.width(), config.mode.height());
        let (gl, cuda_device) = Gl::new(size)?;
        let cuda = Cuda::new(cuda_device, gl.texture(), size)?;
        Self::with(gl, cuda, config)
    }

    /// The same for another size. The graphics card stays open, because opening it again
    /// takes most of the time. After an error, a new encoder is needed.
    pub fn resize(self, config: EncoderConfig) -> Result<Self, Error> {
        let size = (config.mode.width(), config.mode.height());
        let Self {
            session,
            mut cuda,
            mut gl,
            ..
        } = self;
        // Each part uses the ones after it.
        drop(session);
        cuda.release();
        let result = gl
            .resize(size)
            .and_then(|()| cuda.prepare(gl.texture(), size));
        if let Err(e) = result {
            drop(cuda);
            return Err(e);
        }
        Self::with(gl, cuda, config)
    }

    fn with(gl: Gl, cuda: Cuda, config: EncoderConfig) -> Result<Self, Error> {
        let size = (config.mode.width(), config.mode.height());
        let memory = cuda.memory();
        let input = Input {
            device_type: NV_ENC_DEVICE_TYPE_CUDA,
            device: cuda.context().cast(),
            resource_type: NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR,
            // The interface wants the GPU address in a pointer field.
            resource: memory.address as usize as *mut c_void,
            // Named from the highest byte down: red is the first byte in memory.
            format: NV_ENC_BUFFER_FORMAT_ABGR,
            width: memory.width,
            height: memory.height,
            pitch: memory.pitch as u32,
        };
        // SAFETY: context and memory are valid, and `Self` drops them after the
        // session.
        let session = match unsafe { Session::new(input, config) } {
            Ok(session) => session,
            Err(e) => {
                // It uses the texture of the other one.
                drop(cuda);
                return Err(e);
            }
        };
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
