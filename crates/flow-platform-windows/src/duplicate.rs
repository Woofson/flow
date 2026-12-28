//! Captures a screen with Desktop Duplication, for the protected part: Windows Graphics
//! Capture does not work for the system itself.
//!
//! Windows lends one picture at a time, and shows no new one before it has that back. So
//! each one is copied, on the graphics card.

use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use flow_core::capture::{Capture, CapturedFrame, FrameInfo};
use flow_proto::control::Pointer;
use windows::{
    Win32::Graphics::{
        Direct3D11::{D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D},
        Dxgi::{
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIOutput1,
            IDXGIOutputDuplication,
        },
    },
    core::Interface,
};

use crate::{
    Error,
    gpu::Gpu,
    system::{at, now},
};

/// Windows can hand over an empty picture at first, and says so by not telling when it was
/// shown. If nothing changes for this long, it is taken anyway.
const EMPTY: Duration = Duration::from_millis(300);

pub struct Frame {
    texture: Rc<ID3D11Texture2D>,
    info: FrameInfo,
}

impl CapturedFrame for Frame {
    type Image = ID3D11Texture2D;

    fn image(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    fn info(&self) -> FrameInfo {
        self.info
    }
}

/// Whether Windows draws the pointer into the pictures. It does for screens that cannot
/// show one themselves, such as the virtual display, and tells us about it otherwise.
#[derive(Clone)]
pub struct Drawn(Arc<AtomicBool>);

impl Drawn {
    /// What the client should show, so that there is only one pointer.
    pub fn look(&self, look: Option<Pointer>) -> Option<Pointer> {
        if !self.0.load(Ordering::Relaxed) {
            return look;
        }
        Some(Pointer {
            width: 1,
            height: 1,
            hot: (0, 0),
            pixels: vec![0; 4],
        })
    }
}

/// A running capture. Dropping it stops it.
pub struct Duplicate<'a> {
    gpu: &'a Gpu,
    screen: IDXGIOutputDuplication,
    size: (u32, u32),
    /// Those that nobody else has are free.
    textures: Vec<Rc<ID3D11Texture2D>>,
    began: Duration,
    drawn: Drawn,
    number: u64,
    dropped: u64,
}

impl<'a> Duplicate<'a> {
    /// Captures the screen that `gpu` was made for. The thread has to belong to the desktop
    /// that has the screen.
    pub fn start(gpu: &'a Gpu) -> Result<Self, Error> {
        let failed = |e| Error::Graphics("capture the protected screen", e);
        let output: IDXGIOutput1 = gpu.output().cast().map_err(failed)?;
        // SAFETY: the device is from the card that the screen is on.
        let screen = unsafe { output.DuplicateOutput(gpu.device()) }.map_err(failed)?;
        Ok(Self {
            gpu,
            screen,
            size: gpu.size(),
            textures: Vec::new(),
            began: now(),
            drawn: Drawn(Arc::new(AtomicBool::new(true))),
            number: 0,
            dropped: 0,
        })
    }

    pub fn drawn(&self) -> Drawn {
        self.drawn.clone()
    }

    /// Copies a picture that Windows has lent us.
    fn copy(&mut self, image: &ID3D11Texture2D) -> Result<Rc<ID3D11Texture2D>, Error> {
        let mut about = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `about` is valid for writing.
        unsafe { image.GetDesc(&mut about) };
        if (about.Width, about.Height) != self.size {
            return Err(Error::Changed);
        }
        let free = self.textures.iter().find(|t| Rc::strong_count(t) == 1);
        let texture = if let Some(texture) = free {
            Rc::clone(texture)
        } else {
            about.Usage = D3D11_USAGE_DEFAULT;
            about.BindFlags = 0;
            about.CPUAccessFlags = 0;
            about.MiscFlags = 0;
            let mut new = None;
            let failed = |e| Error::Graphics("keep a picture", e);
            // SAFETY: `new` is valid for writing.
            unsafe {
                self.gpu
                    .device()
                    .CreateTexture2D(&about, None, Some(&mut new))
            }
            .map_err(failed)?;
            let new = Rc::new(new.ok_or_else(|| failed(windows::core::Error::empty()))?);
            self.textures.push(Rc::clone(&new));
            new
        };
        // SAFETY: both have the same size and format, and are from this device.
        unsafe { self.gpu.context().CopyResource(&*texture, image) };
        Ok(texture)
    }
}

impl Capture for Duplicate<'_> {
    type Frame = Frame;
    type Error = Error;

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, Error> {
        let failed = |e: windows::core::Error| match e.code() {
            // The screen has a new size, or another desktop has it.
            DXGI_ERROR_ACCESS_LOST => Error::Ended,
            _ => Error::Graphics("capture the protected screen", e),
        };
        let mut about = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut image = None;
        let wait = timeout.as_millis() as u32;
        // SAFETY: both are valid for writing.
        match unsafe { self.screen.AcquireNextFrame(wait, &mut about, &mut image) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            result => result.map_err(failed)?,
        }
        let ready = now();
        if about.LastMouseUpdateTime != 0 {
            let told = about.PointerPosition.Visible.as_bool();
            self.drawn.0.store(!told, Ordering::Relaxed);
        }
        // Without a time, only the pointer has moved.
        let is_new = about.LastPresentTime != 0
            || (self.number == 0 && ready.saturating_sub(self.began) >= EMPTY);
        let texture = match image {
            Some(image) if is_new => {
                let image = image.cast::<ID3D11Texture2D>().map_err(failed);
                image.and_then(|image| self.copy(&image)).map(Some)
            }
            _ => Ok(None),
        };
        // SAFETY: we have one, and do not use it after this.
        unsafe { self.screen.ReleaseFrame() }.map_err(failed)?;
        let Some(texture) = texture? else {
            return Ok(None);
        };
        self.dropped += u64::from(about.AccumulatedFrames.saturating_sub(1));
        self.number += u64::from(about.AccumulatedFrames.max(1));
        let info = FrameInfo {
            number: self.number,
            presented: (about.LastPresentTime > 0).then(|| at(about.LastPresentTime)),
            ready,
        };
        Ok(Some(Frame { texture, info }))
    }

    fn dropped(&self) -> u64 {
        self.dropped
    }
}
