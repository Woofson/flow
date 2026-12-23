//! Feeds NVENC with Direct3D 11 textures.
//!
//! Each image is copied once, on the GPU, into a texture that stays registered
//! with the encoder. Its buffer can then go back to the capture. See
//! `docs/adr/0002`.

use std::{
    thread,
    time::{Duration, Instant},
};

use flow_core::encode::{Encoded, Encoder, EncoderConfig};
use flow_platform_windows::gpu::Gpu;
use windows::{
    Win32::Graphics::{
        Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
        },
        Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
    },
    core::{BOOL, Interface},
};

use super::{
    Error,
    ffi::*,
    session::{Input, Session},
};

/// A HEVC encoder for one stream. It reads images that belong to the `Gpu` it was
/// made with.
pub struct NvencEncoder {
    // Dropped from top to bottom: the session uses the texture.
    session: Session,
    texture: ID3D11Texture2D,
    copied: ID3D11Query,
    context: ID3D11DeviceContext,
    size: (u32, u32),
}

impl NvencEncoder {
    pub fn new(gpu: &Gpu, config: EncoderConfig) -> Result<Self, Error> {
        let (width, height) = (config.mode.width(), config.mode.height());
        let description = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let event = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let (mut texture, mut copied) = (None, None);
        // SAFETY: the descriptions and the places for the results are valid.
        unsafe {
            gpu.device()
                .CreateTexture2D(&description, None, Some(&mut texture))
                .map_err(direct3d("create the input image"))?;
            gpu.device()
                .CreateQuery(&event, Some(&mut copied))
                .map_err(direct3d("create a query"))?;
        }
        let (Some(texture), Some(copied)) = (texture, copied) else {
            return Err(Error::Direct3d(
                "create the input image",
                "no result".into(),
            ));
        };
        let input = Input {
            device_type: NV_ENC_DEVICE_TYPE_DIRECTX,
            device: gpu.device().as_raw(),
            resource_type: NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX,
            resource: texture.as_raw(),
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
            texture,
            copied,
            context: gpu.context().clone(),
            size: (width, height),
        })
    }

    /// Copies the image into our texture, and waits until that is done.
    fn copy_from(&mut self, image: &ID3D11Texture2D) -> Result<(), Error> {
        let failed = direct3d("copy the image");
        // SAFETY: both textures belong to the same device, and `encode` checked
        // that size and format match.
        unsafe {
            self.context.CopyResource(&self.texture, image);
            self.context.End(&self.copied);
            self.context.Flush();
        }
        let mut done = BOOL(0);
        while !done.as_bool() {
            let size = size_of_val(&done) as u32;
            // SAFETY: `done` is valid for writing and has this size. While the copy
            // runs, the call succeeds without changing it.
            unsafe {
                self.context
                    .GetData(&self.copied, Some((&raw mut done).cast()), size, 0)
            }
            .map_err(&failed)?;
            thread::yield_now();
        }
        Ok(())
    }
}

impl Encoder for NvencEncoder {
    type Image = ID3D11Texture2D;
    type Error = Error;

    fn encode(&mut self, image: &ID3D11Texture2D, force_key: bool) -> Result<Encoded<'_>, Error> {
        let mut description = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `description` is valid for writing.
        unsafe { image.GetDesc(&mut description) };
        if (description.Width, description.Height) != self.size {
            let (w, h) = (description.Width, description.Height);
            return Err(Error::WrongImage(format!("its size is {w}x{h}")));
        }
        if description.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            let format = description.Format.0;
            return Err(Error::WrongImage(format!("format {format}")));
        }
        let start = Instant::now();
        self.copy_from(image)?;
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

fn direct3d(what: &'static str) -> impl Fn(windows::core::Error) -> Error {
    move |e| Error::Direct3d(what, e.to_string())
}
