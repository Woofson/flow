//! The clock, and how much memory this program uses.

use std::{sync::OnceLock, time::Duration};

use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo},
        Dxgi::{CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, IDXGIAdapter3, IDXGIFactory1},
    },
    Media::timeBeginPeriod,
    System::{
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    },
    UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS},
};

/// The current time on the clock that all frame timestamps use. Windows Graphics
/// Capture uses the same one.
pub fn now() -> Duration {
    let mut ticks = 0;
    // SAFETY: `ticks` is valid for writing.
    // It cannot fail on any Windows we support, says its documentation.
    let _ = unsafe { QueryPerformanceCounter(&mut ticks) };
    since_start(ticks.max(0) as u64)
}

/// The time of so many ticks of that clock.
fn since_start(ticks: u64) -> Duration {
    static FREQUENCY: OnceLock<u128> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut ticks = 0;
        // SAFETY: as above.
        let _ = unsafe { QueryPerformanceFrequency(&mut ticks) };
        ticks.max(1) as u128
    });
    let nanoseconds = u128::from(ticks) * 1_000_000_000 / frequency;
    Duration::from_nanos(nanoseconds as u64)
}

/// The first refresh of the screen after `now`, and the time between two. Nothing if there
/// are several screens, because Windows does not say which of them it means.
pub fn next_refresh(now: Duration) -> Option<(Duration, Duration)> {
    // SAFETY: takes no pointers.
    if unsafe { GetSystemMetrics(SM_CMONITORS) } != 1 {
        return None;
    }
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is valid for writing and tells its size. Since Windows 8.1, there has
    // to be no window.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.ok()?;
    let last = since_start(info.qpcVBlank);
    let every = since_start(info.qpcRefreshPeriod);
    if every < Duration::from_millis(1) {
        return None;
    }
    // Usually in the past, but it may also be the next one already.
    let ahead = if last > now {
        let whole = (last - now).as_nanos() / every.as_nanos();
        (last - now) - every * u32::try_from(whole).ok()?
    } else {
        let whole = (now - last).as_nanos() / every.as_nanos();
        every * u32::try_from(whole + 1).ok()? - (now - last)
    };
    Some((now + ahead, every))
}

/// Lets this program wait for one millisecond instead of up to 16, until it ends.
pub fn exact_waits() {
    // SAFETY: takes no pointers. If Windows refuses it, waits only end later.
    unsafe { timeBeginPeriod(1) };
}

/// The name of this computer, or nothing if Windows does not tell.
pub fn host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// Memory that only this program uses.
pub fn normal_memory_kb() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of_val(&counters) as u32;
    // SAFETY: the function takes both versions of this struct and tells them
    // apart by the size.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast(), size) }.ok()?;
    Some(counters.PrivateUsage as u64 / 1024)
}

/// Memory on the graphics cards that this program uses.
pub fn graphics_memory_mib() -> Option<u64> {
    // SAFETY: takes no pointers.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut bytes = 0;
    // SAFETY: the calls only read, and end at the first number without a card.
    for adapter in (0..).map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok()) {
        let adapter: IDXGIAdapter3 = windows::core::Interface::cast(&adapter).ok()?;
        let mut info = Default::default();
        // SAFETY: `info` is valid for writing.
        unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }
            .ok()?;
        bytes += info.CurrentUsage;
    }
    Some(bytes >> 20)
}
