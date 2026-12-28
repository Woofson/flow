//! Which desktop has the screen, the mouse and the keyboard.
//!
//! Windows shows prompts for permission, and the field for the password, on a desktop of
//! its own. Only the system itself can see and use that one. A thread belongs to one
//! desktop, and does everything there.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, GENERIC_ALL, HANDLE},
        System::{
            RemoteDesktop::{
                WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
                WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
                WTSSessionInfoEx,
            },
            Shutdown::LockWorkStation,
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
                GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME,
            },
        },
    },
    core::PWSTR,
};

use crate::{
    Error,
    manager::{Manager, Question},
};

/// The one for ordinary programs.
const ORDINARY: &str = "Default";
/// Looking costs a few microseconds.
const LOOK: Duration = Duration::from_millis(20);
/// How often to ask for the protected part while it is needed. It may have ended.
const AGAIN: Duration = Duration::from_millis(500);

/// Whether the threads of this program belong to the desktop that has the screen.
static FOLLOWS: AtomicBool = AtomicBool::new(false);

struct Desktop(HDESK);

impl Desktop {
    /// The one that has the screen now.
    fn current(access: DESKTOP_ACCESS_FLAGS) -> windows::core::Result<Self> {
        // SAFETY: takes no pointers. The result is ours.
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, access) }.map(Self)
    }

    fn name(&self) -> windows::core::Result<String> {
        let mut name = [0_u16; 64];
        let size = size_of_val(&name) as u32;
        // SAFETY: `name` has the size that is given.
        unsafe {
            let to = Some(name.as_mut_ptr().cast());
            GetUserObjectInformationW(HANDLE(self.0.0), UOI_NAME, to, size, None)
        }?;
        let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        Ok(String::from_utf16_lossy(&name[..end]))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: it is ours, and no thread belongs to it: `enter` keeps those.
        let _ = unsafe { CloseDesktop(self.0) };
    }
}

/// Moves this thread to the desktop that has the screen now, and later the threads that
/// call [`follow`]. `None` if that is the ordinary one. For the protected part only.
pub fn enter() -> io::Result<Option<Place>> {
    let name = enter_here()?;
    if name == ORDINARY {
        return Ok(None);
    }
    FOLLOWS.store(true, Ordering::Relaxed);
    Ok(Some(Place(name)))
}

fn enter_here() -> io::Result<String> {
    let desktop = Desktop::current(DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0))?;
    let name = desktop.name()?;
    // SAFETY: the desktop stays open for as long as the program runs, because it is
    // forgotten here. This is called a few times at most.
    unsafe { SetThreadDesktop(desktop.0) }?;
    std::mem::forget(desktop);
    Ok(name)
}

/// To be called by threads that look at the screen or use the mouse and keyboard, before
/// anything else. Does nothing outside of the protected part.
pub(crate) fn follow() {
    if FOLLOWS.load(Ordering::Relaxed) {
        // If this fails, the screen is on its way to another desktop, and we end soon.
        let _ = enter_here();
    }
}

/// A desktop that this program has entered.
pub struct Place(String);

impl Place {
    /// Whether it still has the screen.
    pub fn has_screen(&self) -> bool {
        Desktop::current(DESKTOP_READOBJECTS)
            .and_then(|desktop| desktop.name())
            .is_ok_and(|name| name == self.0)
    }
}

/// Whether an ordinary program can do nothing with the screen at the moment.
fn is_out_of_reach() -> bool {
    matches!(Desktop::current(DESKTOP_READOBJECTS), Err(e) if e.code() == E_ACCESSDENIED)
}

/// Asks the manager for the protected part whenever it is needed, until this is dropped.
pub struct Watch {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// `failed` hears once why the protected part cannot come.
    pub fn start(manager: Manager, failed: impl Fn(Error) + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new().name("desktop".into()).spawn({
            let stop = Arc::clone(&stop);
            move || {
                let mut asked: Option<Instant> = None;
                let mut said = false;
                while !stop.load(Ordering::Relaxed) {
                    if !is_out_of_reach() {
                        asked = None;
                    } else if asked.is_none_or(|at| at.elapsed() >= AGAIN) {
                        asked = Some(Instant::now());
                        if let Err(e) = manager.ask(Question::Protected)
                            && !std::mem::replace(&mut said, true)
                        {
                            failed(e);
                        }
                    }
                    thread::sleep(LOOK);
                }
            }
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// `None` if Windows does not tell.
fn is_locked() -> Option<bool> {
    let mut about = PWSTR::null();
    let mut size = 0;
    // SAFETY: Windows gives this structure for this question, unless the size says that it
    // is less. It is freed after the number was read.
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut about,
            &mut size,
        )
        .ok()?;
        let info = about.0.cast::<WTSINFOEXW>();
        let flags = (size as usize >= size_of::<WTSINFOEXW>() && (*info).Level == 1)
            .then(|| (*info).Data.WTSInfoExLevel1.SessionFlags as u32);
        WTSFreeMemory(about.0.cast());
        match flags? {
            WTS_SESSIONSTATE_LOCK => Some(true),
            WTS_SESSIONSTATE_UNLOCK => Some(false),
            _ => None,
        }
    }
}

/// Remembers whether the computer was locked at any time during a session. Whoever has
/// unlocked it then did that from far away, and nobody may be sitting in front of it.
pub struct LockWatch {
    was: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl LockWatch {
    pub fn start() -> io::Result<Self> {
        let was = Arc::new(AtomicBool::new(is_locked() == Some(true)));
        let stop = Arc::new(AtomicBool::new(false));
        thread::Builder::new().name("lock".into()).spawn({
            let (was, stop) = (Arc::clone(&was), Arc::clone(&stop));
            move || {
                while !stop.load(Ordering::Relaxed) {
                    if is_locked() == Some(true) {
                        was.store(true, Ordering::Relaxed);
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        })?;
        Ok(Self { was, stop })
    }

    /// Locks the computer again if somebody has unlocked it. Returns whether it did.
    pub fn lock_again(&self) -> io::Result<bool> {
        let unlocked = self.was.load(Ordering::Relaxed) && is_locked() != Some(true);
        if unlocked {
            // SAFETY: takes no pointers.
            unsafe { LockWorkStation() }?;
        }
        Ok(unlocked)
    }
}

impl Drop for LockWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
