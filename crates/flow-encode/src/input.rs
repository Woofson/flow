//! The image that an encoder on Windows reads, a Direct3D 11 texture.
//!
//! Each image is copied once, on the GPU, into a texture that stays with the encoder. Its
//! buffer can then go back to the capture. See `docs/adr/0002`.

use std::thread;

use flow_platform_windows::gpu::Gpu;
use windows::{
    Win32::Graphics::{
        Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
        },
        Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
    },
    core::BOOL,
};

pub(crate) enum Error {
    Direct3d(&'static str, String),
    /// The image does not fit the encoder's settings.
    WrongImage(String),
}

pub(crate) struct Input {
    texture: ID3D11Texture2D,
    copied: ID3D11Query,
    context: ID3D11DeviceContext,
    size: (u32, u32),
}

impl Input {
    pub(crate) fn new(gpu: &Gpu, size: (u32, u32)) -> Result<Self, Error> {
        let description = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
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
        Ok(Self {
            texture,
            copied,
            context: gpu.context().clone(),
            size,
        })
    }

    pub(crate) fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// Copies the image into our texture, and waits until that is done. The image has to
    /// belong to the `Gpu` that this was made with.
    pub(crate) fn copy_from(&mut self, image: &ID3D11Texture2D) -> Result<(), Error> {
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
        let failed = direct3d("copy the image");
        // SAFETY: both textures belong to the same device, and their size and format match.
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

fn direct3d(what: &'static str) -> impl Fn(windows::core::Error) -> Error {
    move |e| Error::Direct3d(what, e.to_string())
}
