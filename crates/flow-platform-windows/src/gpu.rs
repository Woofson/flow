//! The graphics card that a screen is on.

use windows::{
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
            },
            Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1},
            Gdi::HMONITOR,
        },
    },
    core::Interface,
};

use crate::Error;

/// A Direct3D device on the card that a screen is on. Capture and encoder have to
/// share one, because an image can only be read by the device it belongs to.
pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter: IDXGIAdapter1,
    monitor: HMONITOR,
    area: RECT,
}

impl Gpu {
    /// `screen` is a name such as `\\.\DISPLAY7`.
    pub fn of_screen(screen: &str) -> Result<Self, Error> {
        let failed = |e| Error::Graphics("look for the screen", e);
        // SAFETY: takes no pointers.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(failed)?;
        // SAFETY: the calls only read, and end at the first number that is not used.
        for adapter in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
            // SAFETY: as above.
            for output in (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok()) {
                // SAFETY: the output is valid.
                let output = unsafe { output.GetDesc() }.map_err(failed)?;
                let name = String::from_utf16_lossy(&output.DeviceName);
                if name.trim_end_matches('\0') == screen {
                    return Self::new(adapter, output.Monitor, output.DesktopCoordinates);
                }
            }
        }
        Err(Error::NoScreen(screen.to_owned()))
    }

    fn new(adapter: IDXGIAdapter1, monitor: HMONITOR, area: RECT) -> Result<Self, Error> {
        let failed = |e| Error::Graphics("use the graphics card", e);
        let (mut device, mut context) = (None, None);
        // SAFETY: the pointers are valid for writing. A given adapter requires the
        // driver type "unknown".
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(failed)?;
        let (Some(device), Some(context)) = (device, context) else {
            return Err(failed(windows::core::Error::empty()));
        };
        // Windows Graphics Capture uses the device from its own threads.
        let shared: ID3D11Multithread = context.cast().map_err(failed)?;
        // SAFETY: takes no pointers. The result is the old setting.
        let _ = unsafe { shared.SetMultithreadProtected(true) };
        Ok(Self {
            device,
            context,
            adapter,
            monitor,
            area,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub(crate) fn adapter(&self) -> &IDXGIAdapter1 {
        &self.adapter
    }

    pub(crate) fn monitor(&self) -> HMONITOR {
        self.monitor
    }

    /// Where the screen is on the desktop.
    pub(crate) fn area(&self) -> RECT {
        self.area
    }
}
