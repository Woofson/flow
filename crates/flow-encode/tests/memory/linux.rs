//! Pictures in the memory of a card, through its kernel driver.

use std::{env, fs::File, path::PathBuf, sync::Arc};

use flow_core::encode::EncoderConfig;
use flow_encode::vaapi::Error;
pub use flow_encode::vaapi::VaapiEncoder as OtherEncoder;
use flow_platform_linux::capture::DmaBuf;
use gbm::{BufferObject, BufferObjectFlags, Device, Format};

pub type Image = Arc<DmaBuf>;
pub type Memory = BufferObject<()>;

pub struct Card {
    path: PathBuf,
    device: Device<File>,
}

impl Card {
    pub fn open() -> Self {
        let path = env::var_os("FLOW_CARD").map_or("/dev/dri/renderD128".into(), PathBuf::from);
        let file = File::options().read(true).write(true).open(&path).unwrap();
        let device = Device::new(file).unwrap();
        Self { path, device }
    }

    pub fn encoder(&self, config: EncoderConfig) -> Result<OtherEncoder, Error> {
        OtherEncoder::new(&self.path, config)
    }

    pub fn resize(&self, old: OtherEncoder, config: EncoderConfig) -> Result<OtherEncoder, Error> {
        old.resize(config)
    }

    pub fn picture(&self, index: usize, (w, h): (u32, u32), pixels: &[u8]) -> (Image, Memory) {
        let usage = BufferObjectFlags::LINEAR | BufferObjectFlags::RENDERING;
        let mut memory = self
            .device
            .create_buffer_object::<()>(w, h, Format::Xrgb8888, usage)
            .unwrap();
        memory
            .map_mut(0, 0, w, h, |map| {
                let stride = map.stride() as usize;
                let rows = map.buffer_mut().chunks_mut(stride);
                for (row, drawn) in rows.zip(pixels.chunks((w * 4) as usize)) {
                    row[..drawn.len()].copy_from_slice(drawn);
                }
            })
            .unwrap();
        let image = Arc::new(DmaBuf {
            fd: memory.fd().unwrap(),
            index,
            width: w,
            height: h,
            fourcc: Format::Xrgb8888 as u32,
            modifier: memory.modifier().into(),
            stride: memory.stride(),
            offset: memory.offset(0),
        });
        (image, memory)
    }
}
