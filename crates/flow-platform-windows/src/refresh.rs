//! Watches when the screen that a window is on gets refreshed.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput},
        Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow},
    },
    Media::{timeBeginPeriod, timeEndPeriod},
};

use crate::{rhythm::Rhythm, system::now};

/// After so many refreshes, look whether the window is on another screen.
const LOOK: u32 = 30;
/// How long to wait before trying again, if there is no screen or it is off.
const PAUSE: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Shared {
    rhythm: Mutex<Rhythm>,
    stop: AtomicBool,
}

/// Also lets this program wait for one millisecond instead of up to 16, as long as it lives.
pub struct Refreshes(Arc<Shared>);

impl Refreshes {
    /// `window` is the handle of a window. If that is gone, the main screen counts.
    pub fn new(window: isize) -> Self {
        // SAFETY: takes no pointers. If Windows refuses it, waits only end later.
        unsafe { timeBeginPeriod(1) };
        let shared = Arc::<Shared>::default();
        let theirs = shared.clone();
        thread::spawn(move || {
            while !theirs.stop.load(Ordering::Relaxed) {
                if watch(window, &theirs).is_none() {
                    thread::sleep(PAUSE);
                }
            }
        });
        Self(shared)
    }

    /// The first refresh after `now`, and the time between two.
    pub fn next(&self, now: Duration) -> Option<(Duration, Duration)> {
        let rhythm = self.0.rhythm.lock();
        rhythm.unwrap_or_else(PoisonError::into_inner).next(now)
    }
}

impl Drop for Refreshes {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
        // SAFETY: takes no pointers, and `new` began it.
        unsafe { timeEndPeriod(1) };
    }
}

/// Watches the screen of the window until that may be another one. Returns nothing if there
/// is no screen to watch.
fn watch(window: isize, shared: &Shared) -> Option<()> {
    // SAFETY: a handle that is not valid any more gives the nearest screen, or none.
    let screen = unsafe { MonitorFromWindow(HWND(window as _), MONITOR_DEFAULTTONEAREST) };
    let output = output(screen)?;
    *shared.rhythm.lock().unwrap_or_else(PoisonError::into_inner) = Rhythm::default();
    loop {
        for _ in 0..LOOK {
            if shared.stop.load(Ordering::Relaxed) {
                return Some(());
            }
            let before = now();
            // SAFETY: takes no pointers.
            unsafe { output.WaitForVBlank() }.ok()?;
            let at = now();
            // A screen that is off may not let us wait at all.
            if at.saturating_sub(before) < Duration::from_micros(50) {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            let rhythm = &shared.rhythm;
            rhythm
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refreshed(at);
        }
        // SAFETY: as above.
        if unsafe { MonitorFromWindow(HWND(window as _), MONITOR_DEFAULTTONEAREST) } != screen {
            return Some(());
        }
    }
}

fn output(screen: HMONITOR) -> Option<IDXGIOutput> {
    // SAFETY: takes no pointers.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    // SAFETY: these calls only read, and end at the first number without a card or screen.
    let cards = (0..).map_while(|card| unsafe { factory.EnumAdapters1(card) }.ok());
    let mut outputs = cards.flat_map(|card| {
        // SAFETY: as above.
        (0..).map_while(move |output| unsafe { card.EnumOutputs(output) }.ok())
    });
    // SAFETY: only reads.
    outputs.find(|output| unsafe { output.GetDesc() }.is_ok_and(|about| about.Monitor == screen))
}
