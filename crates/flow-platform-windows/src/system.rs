//! The clock, and how much memory this program uses.

use std::{sync::OnceLock, time::Duration};

use windows::Win32::{
    Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, IDXGIAdapter3, IDXGIFactory1,
    },
    Media::timeBeginPeriod,
    System::{
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::GetCurrentProcess,
    },
    UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
};

/// Lets this program wait for one millisecond instead of up to 16, until it ends.
pub fn wait_precisely() {
    // SAFETY: takes no pointers. If Windows refuses it, waits only end later.
    unsafe { timeBeginPeriod(1) };
}

/// Screens then have their real size for this program, whatever size Windows draws texts in.
/// To be called before anything looks at a screen.
pub fn see_real_pixels() {
    // SAFETY: takes no pointers. It fails if that was chosen already.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The current time on the clock that all frame timestamps use. Windows Graphics
/// Capture uses the same one.
pub fn now() -> Duration {
    let mut ticks = 0;
    // It cannot fail on any Windows we support, says its documentation.
    // SAFETY: `ticks` is valid for writing.
    let _ = unsafe { QueryPerformanceCounter(&mut ticks) };
    at(ticks)
}

/// The time on that clock when Windows had counted this many ticks.
pub(crate) fn at(ticks: i64) -> Duration {
    static FREQUENCY: OnceLock<u128> = OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut ticks = 0;
        // SAFETY: as in `now`.
        let _ = unsafe { QueryPerformanceFrequency(&mut ticks) };
        ticks.max(1) as u128
    });
    let nanoseconds = ticks.max(0) as u128 * 1_000_000_000 / frequency;
    Duration::from_nanos(nanoseconds as u64)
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
