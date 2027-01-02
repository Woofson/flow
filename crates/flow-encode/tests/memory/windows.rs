//! Pictures in the memory of the card that the desktop is on, through Direct3D 11.

use flow_core::encode::EncoderConfig;
pub use flow_encode::amf::AmfEncoder as OtherEncoder;
use flow_encode::amf::Error;
use flow_platform_windows::gpu::Gpu;
use windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, ID3D11Texture2D,
    },
    Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
};

pub type Image = ID3D11Texture2D;
/// The image keeps its memory by itself here.
pub type Memory = ();

pub struct Card(Gpu);

impl Card {
    pub fn open() -> Self {
        Self(Gpu::of_desktop().unwrap())
    }

    pub fn encoder(&self, config: EncoderConfig) -> Result<OtherEncoder, Error> {
        OtherEncoder::new(&self.0, config)
    }

    /// The host makes a new one too.
    pub fn resize(&self, old: OtherEncoder, config: EncoderConfig) -> Result<OtherEncoder, Error> {
        drop(old);
        self.encoder(config)
    }

    pub fn picture(&self, _index: usize, (w, h): (u32, u32), pixels: &[u8]) -> (Image, Memory) {
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        let about = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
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
        let data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast(),
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut image = None;
        // SAFETY: the description fits the pixels, which are copied before this returns.
        unsafe {
            self.0
                .device()
                .CreateTexture2D(&about, Some(&data), Some(&mut image))
        }
        .unwrap();
        (image.unwrap(), ())
    }
}
