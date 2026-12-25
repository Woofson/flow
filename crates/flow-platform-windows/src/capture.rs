//! Captures a screen into GPU textures with Windows Graphics Capture.
//!
//! Windows calls us on a thread of its own for every new picture, and each frame
//! is handed over through [`Latest`]. Pixels are never read or copied by the CPU.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use flow_core::{
    capture::{Capture, CapturedFrame, FrameInfo},
    latest::{Latest, Taken},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Graphics::{Direct3D11::ID3D11Texture2D, Dxgi::IDXGIDevice},
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize,
        },
    },
    core::{IInspectable, Interface, factory},
};

use crate::{Error, gpu::Gpu, system::now};

/// One buffer being filled, one waiting, one in use by the caller, one spare.
const BUFFERS: i32 = 4;
/// Without this, Windows waits at least 16 ms between frames, and then misses
/// every other picture of a 60 Hz screen.
const MIN_INTERVAL: TimeSpan = TimeSpan { Duration: 10_000 };

/// A captured frame. All times are on the clock of [`crate::system::now`].
pub struct Frame {
    texture: ID3D11Texture2D,
    info: FrameInfo,
    frame: Direct3D11CaptureFrame,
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

impl Drop for Frame {
    fn drop(&mut self) {
        // Gives the buffer back. It fails only if the capture has ended.
        let _ = self.frame.Close();
    }
}

type Slot = Latest<Result<Frame, Error>>;

/// A running capture. Dropping it stops it.
pub struct ScreenCapture {
    latest: Arc<Slot>,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    // Tells us when the screen goes away, for as long as it exists.
    _item: GraphicsCaptureItem,
}

impl ScreenCapture {
    /// Captures the screen that `gpu` was made for, without the mouse pointer.
    pub fn start(gpu: &Gpu) -> Result<Self, Error> {
        Self::begin(gpu).map_err(|e| Error::Graphics("capture the screen", e))
    }

    fn begin(gpu: &Gpu) -> windows::core::Result<Self> {
        // SAFETY: takes no pointers. It fails if this thread already chose
        // another mode, which works too.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let device: IDXGIDevice = gpu.device().cast()?;
        // SAFETY: the device is valid.
        let device = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device) }?;
        let device: IDirect3DDevice = device.cast()?;
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        // SAFETY: a monitor that is gone gives an error, nothing worse.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(gpu.monitor()) }?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            BUFFERS,
            size,
        )?;
        let latest = Arc::new(Slot::default());
        let numbers = AtomicU64::new(0);
        pool.FrameArrived(&TypedEventHandler::new({
            let latest = Arc::clone(&latest);
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                let ready = now();
                let frame = pool.ok()?.TryGetNextFrame()?;
                let number = numbers.fetch_add(1, Ordering::Relaxed);
                let frame = take(frame, size, number, ready);
                let failed = frame.is_err();
                latest.put(frame);
                if failed {
                    latest.close();
                }
                Ok(())
            }
        }))?;
        item.Closed(&TypedEventHandler::<_, IInspectable>::new({
            let latest = Arc::clone(&latest);
            move |_, _| {
                latest.close();
                Ok(())
            }
        }))?;
        let session = pool.CreateCaptureSession(&item)?;
        session.SetIsCursorCaptureEnabled(false)?;
        // The rest only exists in newer versions of Windows. Without it there is a
        // yellow border, and a lower frame rate that shows up in the report.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetMinUpdateInterval(MIN_INTERVAL);
        // Built first, so that an error stops what was started.
        let capture = Self {
            latest,
            pool,
            session,
            _item: item,
        };
        capture.session.StartCapture()?;
        Ok(capture)
    }
}

fn take(
    frame: Direct3D11CaptureFrame,
    size: SizeInt32,
    number: u64,
    ready: Duration,
) -> Result<Frame, Error> {
    let failed = |e| Error::Graphics("read a captured frame", e);
    let content = frame.ContentSize().map_err(failed)?;
    if (content.Width, content.Height) != (size.Width, size.Height) {
        let _ = frame.Close();
        return Err(Error::Changed);
    }
    let surface = frame.Surface().map_err(failed)?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(failed)?;
    // SAFETY: the surface of a captured frame is a texture.
    let texture = unsafe { access.GetInterface() }.map_err(failed)?;
    // Counted in steps of 100 ns.
    let shown = frame.SystemRelativeTime().map_err(failed)?.Duration;
    let presented = u64::try_from(shown)
        .ok()
        .map(|t| Duration::from_nanos(t.saturating_mul(100)));
    Ok(Frame {
        texture,
        info: FrameInfo {
            number,
            presented,
            ready,
        },
        frame,
    })
}

impl Capture for ScreenCapture {
    type Frame = Frame;
    type Error = Error;

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, Error> {
        match self.latest.take(timeout) {
            Taken::Item(frame) => frame.map(Some),
            Taken::Empty => Ok(None),
            Taken::Closed => Err(Error::Ended),
        }
    }

    fn dropped(&self) -> u64 {
        self.latest.replaced()
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        // Both fail only if Windows already ended the capture.
        let _ = self.session.Close();
        let _ = self.pool.Close();
        // A frame that nobody took would keep the pool alive, and the pool keeps our
        // handler with the frame. The graphics card would then stay in use.
        self.latest.close();
        self.latest.take(Duration::ZERO);
    }
}
