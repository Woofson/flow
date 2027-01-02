//! The graphics card that a screen is on.

use flow_core::display::DisplayMode;
use windows::{
    Win32::{
        Foundation::{HMODULE, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::{
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
                ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
            },
            Dxgi::{
                CreateDXGIFactory1, DXGI_OUTPUT_DESC, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
            },
            Gdi::{
                GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
            },
        },
    },
    core::Interface,
};

use crate::{Error, layout::refresh_rate};

/// A Direct3D device on the card that a screen is on. Capture and encoder have to
/// share one, because an image can only be read by the device it belongs to.
#[derive(Clone)]
pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput,
    monitor: HMONITOR,
    area: RECT,
}

/// Who made the card. It decides how we encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Maker {
    Nvidia,
    Amd,
    Other,
}

impl Maker {
    /// From the number on the PCI bus.
    fn of(number: u32) -> Self {
        match number {
            0x10de => Self::Nvidia,
            0x1002 => Self::Amd,
            _ => Self::Other,
        }
    }
}

/// The makers and names of the cards that the host can use, each one once: while a client is
/// connected, the virtual screen looks like a second card with the name of the real one.
pub fn cards() -> Vec<(Maker, String)> {
    // SAFETY: takes no pointers.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    // SAFETY: the calls only read, and end at the first number that is not used.
    let adapters = (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok());
    // SAFETY: the adapter is valid.
    let about = adapters.filter_map(|adapter| unsafe { adapter.GetDesc1() }.ok());
    let cards = about.map(|about| {
        let name = String::from_utf16_lossy(&about.Description);
        let name = name.trim_end_matches('\0').trim().to_owned();
        (Maker::of(about.VendorId), name)
    });
    let ours = cards.filter(|(maker, name)| *maker != Maker::Other && !name.is_empty());
    let mut cards: Vec<_> = ours.collect();
    cards.sort();
    cards.dedup();
    cards
}

impl Gpu {
    /// `screen` is a name such as `\\.\DISPLAY7`.
    pub fn of_screen(screen: &str) -> Result<Self, Error> {
        Self::find(|about| {
            let name = String::from_utf16_lossy(&about.DeviceName);
            name.trim_end_matches('\0') == screen
        })?
        .ok_or_else(|| Error::NoScreen(screen.to_owned()))
    }

    /// The first screen that shows the desktop. During a session, there is only one.
    pub fn of_desktop() -> Result<Self, Error> {
        Self::find(|about| about.AttachedToDesktop.as_bool())?.ok_or_else(|| Error::NoDesktop)
    }

    /// The one with the taskbar, where the desktop begins.
    pub fn of_main_screen() -> Result<Self, Error> {
        Self::find(|about| {
            let at = about.DesktopCoordinates;
            about.AttachedToDesktop.as_bool() && (at.left, at.top) == (0, 0)
        })?
        .ok_or_else(|| Error::NoDesktop)
    }

    /// Whether it still is the main screen, with the same size.
    pub fn is_main(&self) -> bool {
        // SAFETY: takes no pointers.
        let main = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        let mut about = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `about` knows its size and is valid for writing.
        let known = unsafe { GetMonitorInfoW(main, &mut about) }.as_bool();
        main == self.monitor && known && about.rcMonitor == self.area
    }

    /// The name that Windows gives the screen, such as `\\.\DISPLAY1`.
    pub fn name(&self) -> Result<String, Error> {
        // SAFETY: the output is valid.
        let about = unsafe { self.output.GetDesc() }
            .map_err(|e| Error::Graphics("look for the screen", e))?;
        let name = String::from_utf16_lossy(&about.DeviceName);
        Ok(name.trim_end_matches('\0').to_owned())
    }

    /// The size and the refresh rate of the screen.
    pub fn mode(&self) -> Result<DisplayMode, Error> {
        let (width, height) = self.size();
        let rate = refresh_rate(&self.name()?)?;
        // Some screens do not tell.
        let rate = if rate == 0 { 60 } else { rate.min(500) };
        DisplayMode::new(width, height, rate).map_err(|_| Error::Size(width, height))
    }

    fn find(is_it: impl Fn(&DXGI_OUTPUT_DESC) -> bool) -> Result<Option<Self>, Error> {
        let failed = |e| Error::Graphics("look for the screen", e);
        // SAFETY: takes no pointers.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(failed)?;
        // SAFETY: the calls only read, and end at the first number that is not used.
        for adapter in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
            // SAFETY: as above.
            for output in (0..).map_while(|i| unsafe { adapter.EnumOutputs(i) }.ok()) {
                // SAFETY: the output is valid.
                let about = unsafe { output.GetDesc() }.map_err(failed)?;
                if is_it(&about) {
                    return Self::new(adapter, output, &about).map(Some);
                }
            }
        }
        Ok(None)
    }

    fn new(
        adapter: IDXGIAdapter1,
        output: IDXGIOutput,
        about: &DXGI_OUTPUT_DESC,
    ) -> Result<Self, Error> {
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
            output,
            monitor: about.Monitor,
            area: about.DesktopCoordinates,
        })
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub fn maker(&self) -> Maker {
        // SAFETY: the adapter is valid.
        let about = unsafe { self.adapter.GetDesc1() };
        about.map_or(Maker::Other, |about| Maker::of(about.VendorId))
    }

    pub(crate) fn adapter(&self) -> &IDXGIAdapter1 {
        &self.adapter
    }

    pub(crate) fn output(&self) -> &IDXGIOutput {
        &self.output
    }

    /// Width and height of the screen.
    pub fn size(&self) -> (u32, u32) {
        let RECT {
            left,
            top,
            right,
            bottom,
        } = self.area;
        ((right - left).max(1) as u32, (bottom - top).max(1) as u32)
    }

    pub(crate) fn monitor(&self) -> HMONITOR {
        self.monitor
    }

    /// Where the screen is on the desktop.
    pub(crate) fn area(&self) -> RECT {
        self.area
    }
}
