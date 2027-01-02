//! Which desktop has the screen, the mouse and the keyboard.
//!
//! Windows shows prompts for permission, and the field for the password, on a desktop of
//! its own. Only the system itself can see and use that one. A thread belongs to one
//! desktop, and does everything there.

use std::{
    fmt, io,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_proto::control::Cover;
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
        UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN},
    },
    core::PWSTR,
};

use crate::{
    Error,
    manager::{Manager, Question},
    rights::is_above_us_in_front,
};

/// The one for ordinary programs.
const ORDINARY: &str = "Default";
/// Looking costs a few microseconds.
const LOOK: Duration = Duration::from_millis(20);
/// Asking whether the computer is locked costs half a millisecond.
const NOW_AND_THEN: Duration = Duration::from_millis(250);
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
pub(crate) fn is_out_of_reach() -> bool {
    matches!(Desktop::current(DESKTOP_READOBJECTS), Err(e) if e.code() == E_ACCESSDENIED)
}

/// Whether the user of this program has the desktop: it is not locked, and Windows does not ask
/// for permission.
pub fn is_open() -> bool {
    !is_out_of_reach() && is_locked() != Some(true)
}

/// Something that is done again and again in a thread of its own, until this is dropped.
struct Repeated {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Repeated {
    fn start(every: Duration, mut work: impl FnMut() + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new().name("desktop".into()).spawn({
            let stop = Arc::clone(&stop);
            move || {
                while !stop.load(Ordering::Relaxed) {
                    work();
                    thread::park_timeout(every);
                }
            }
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Repeated {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Watches for what an ordinary program can neither show nor control, until it is dropped.
pub struct CoverWatch(#[allow(dead_code)] Repeated);

impl CoverWatch {
    /// `tell` hears it again and again. With `administrators`, also of their programs, for a
    /// host that uses the mouse and keyboard with ordinary rights.
    pub fn start(
        administrators: bool,
        tell: impl Fn(Option<Cover>) + Send + 'static,
    ) -> io::Result<Self> {
        let mut last = None;
        Repeated::start(NOW_AND_THEN, move || {
            // While it is locked, the clock could be seen, but not the field for the password.
            let found = if is_locked() == Some(true) {
                Some(Cover::Locked)
            } else if is_out_of_reach() {
                Some(Cover::Prompt)
            } else if administrators && is_above_us_in_front() {
                Some(Cover::Administrator)
            } else {
                None
            };
            // Locking looks like a prompt at first, because Windows says a little later that
            // it is locked. And some windows are in front only for a moment.
            if matches!(found, None | Some(Cover::Locked)) || found == last {
                tell(found);
            }
            last = found;
        })
        .map(Self)
    }
}

/// Asks the manager for the protected part whenever it is needed, until this is dropped.
pub struct Watch(#[allow(dead_code)] Repeated);

impl Watch {
    /// `failed` hears once why the protected part cannot come.
    pub fn start(manager: Manager, failed: impl Fn(Error) + Send + 'static) -> io::Result<Self> {
        Self::when(is_out_of_reach, manager, failed)
    }

    /// The same while nobody is signed in, when it is always needed.
    pub fn always(manager: Manager, failed: impl Fn(Error) + Send + 'static) -> io::Result<Self> {
        Self::when(|| true, manager, failed)
    }

    fn when(
        is_needed: fn() -> bool,
        manager: Manager,
        failed: impl Fn(Error) + Send + 'static,
    ) -> io::Result<Self> {
        let mut asked: Option<Instant> = None;
        let mut said = false;
        Repeated::start(LOOK, move || {
            if !is_needed() {
                asked = None;
            } else if asked.is_none_or(|at| at.elapsed() >= AGAIN) {
                asked = Some(Instant::now());
                if let Err(e) = manager.ask(Question::Protected)
                    && !std::mem::replace(&mut said, true)
                {
                    failed(e);
                }
            }
        })
        .map(Self)
    }
}

/// Locks the computer.
pub fn lock() -> io::Result<()> {
    // SAFETY: takes no pointers.
    unsafe { LockWorkStation() }?;
    Ok(())
}

/// Whether the computer is locked, or is within this time: Windows does not lock it at once.
pub fn is_locked_within(limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        if is_locked() == Some(true) {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        thread::sleep(LOOK);
    }
}

/// Whether the user is signing out, or the computer shuts down.
pub fn session_ends() -> bool {
    // SAFETY: takes no pointers.
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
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

/// Whether to lock the computer when a session ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lock {
    On,
    Off,
    /// Only if it was locked at any time during the session.
    #[default]
    Auto,
}

impl Lock {
    /// `is` and `was` say whether it is locked, now and at any time.
    fn is_due(self, is: bool, was: bool) -> bool {
        !is && match self {
            Self::On => true,
            Self::Off => false,
            Self::Auto => was,
        }
    }
}

impl fmt::Display for Lock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Auto => "auto",
        })
    }
}

impl FromStr for Lock {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let all = [Self::On, Self::Off, Self::Auto];
        let found = all.into_iter().find(|lock| lock.to_string() == text);
        found.ok_or("it can be on, off or auto")
    }
}

/// Remembers whether the computer was locked at any time during a session. Whoever has
/// unlocked it then did that from far away, and nobody may be sitting in front of it.
pub struct LockWatch {
    lock: Lock,
    was: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl LockWatch {
    /// `was` says that it counts as locked before, whatever Windows says.
    pub fn start(lock: Lock, was: bool) -> io::Result<Self> {
        let was = Arc::new(AtomicBool::new(was || is_locked() == Some(true)));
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
        Ok(Self { lock, was, stop })
    }

    /// To be called at the end of the session. Returns whether it has locked the computer.
    pub fn finish(&self) -> io::Result<bool> {
        let was = self.was.load(Ordering::Relaxed);
        let is_due = self.lock.is_due(is_locked() == Some(true), was);
        if is_due {
            self::lock()?;
        }
        Ok(is_due)
    }
}

impl Drop for LockWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_locks_only_what_is_open() {
        for lock in [Lock::On, Lock::Off, Lock::Auto] {
            assert_eq!(lock.to_string().parse(), Ok(lock));
            assert!(!lock.is_due(true, true));
        }
        assert!("On".parse::<Lock>().is_err());
        let due = |lock: Lock| (lock.is_due(false, false), lock.is_due(false, true));
        assert_eq!(due(Lock::On), (true, true));
        assert_eq!(due(Lock::Off), (false, false));
        assert_eq!(due(Lock::Auto), (false, true));
    }
}
