//! Where windows have room.

use flow_core::place::Place;
use windows::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
};

/// The screen with this window, without the taskbar. `window` is the handle of a window.
pub fn free(window: isize) -> Option<Place> {
    // SAFETY: a handle that is not valid any more gives the nearest screen, or none.
    let screen = unsafe { MonitorFromWindow(HWND(window as _), MONITOR_DEFAULTTONEAREST) };
    let mut about = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `about` knows its size and is valid for writing.
    let known = unsafe { GetMonitorInfoW(screen, &mut about) }.as_bool();
    let area = about.rcWork;
    known.then_some(Place {
        x: area.left,
        y: area.top,
        width: area.right - area.left,
        height: area.bottom - area.top,
    })
}
