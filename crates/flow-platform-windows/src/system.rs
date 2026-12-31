//! The clock, and how much memory this program uses.

use std::{sync::OnceLock, time::Duration};

use windows::{
    Win32::{
        Graphics::Dxgi::{
            CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, IDXGIAdapter3, IDXGIFactory1,
        },
        Media::timeBeginPeriod,
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW},
            Threading::GetCurrentProcess,
        },
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
    },
    core::PWSTR,
};
use windows_registry::LOCAL_MACHINE;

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

/// What Windows says about itself under this name.
fn about(name: &str) -> Option<String> {
    let key = LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    key.ok()?.get_string(name).ok()
}

/// As [`system_name`], with the exact version, for a report of a problem.
pub fn system_details() -> String {
    match about("CurrentBuildNumber") {
        Some(build) => format!("{}, build {build}", system_name()),
        None => system_name(),
    }
}

/// What people call this Windows.
pub fn system_name() -> String {
    // Windows 11 still calls itself 10 in most places. Only this number is different.
    let build = about("CurrentBuildNumber").and_then(|build| build.parse().ok());
    name_of(build, about("InstallationType").as_deref()).into()
}

fn name_of(build: Option<u32>, kind: Option<&str>) -> &'static str {
    match (kind, build) {
        // Its numbers are those of the others.
        (Some(kind), _) if kind != "Client" => "Windows Server",
        (_, Some(22000..)) => "Windows 11",
        (_, Some(10240..)) => "Windows 10",
        _ => "Windows",
    }
}

#[test]
fn every_windows_has_a_name() {
    for (build, kind, name) in [
        (Some(26200), Some("Client"), "Windows 11"),
        (Some(19045), Some("Client"), "Windows 10"),
        (Some(26100), Some("Server"), "Windows Server"),
        (Some(20348), Some("Server Core"), "Windows Server"),
        (Some(22000), None, "Windows 11"),
        (None, None, "Windows"),
    ] {
        assert_eq!(name_of(build, kind), name);
    }
}

/// The name of this computer as the user has typed it, or nothing if Windows does not tell.
pub fn host_name() -> String {
    // The other name, from the time before the internet, only has large letters.
    let mut name = [0; 256];
    let mut length = name.len() as u32;
    let buffer = Some(PWSTR(name.as_mut_ptr()));
    // SAFETY: the buffer has the length that is given, and outlives the call.
    let asked =
        unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, buffer, &raw mut length) };
    match asked {
        // Without the zero at the end.
        Ok(()) if length > 0 => String::from_utf16_lossy(&name[..length as usize]),
        _ => std::env::var("COMPUTERNAME").unwrap_or_default(),
    }
}

#[test]
fn the_name_is_the_same_except_for_its_letters() {
    let old = std::env::var("COMPUTERNAME").unwrap();
    // The old one has at most 15 letters.
    assert!(host_name().to_uppercase().starts_with(&old));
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
