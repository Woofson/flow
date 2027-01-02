//! Locks the desktop again after a client has unlocked it, and makes sure that it is really
//! locked.
//!
//! A lock that starts while an output goes away can stay incomplete for good: hyprlock runs,
//! but the desktop stays visible, and it does not listen to anything. So the desktop is
//! only locked after the virtual display is gone, and Hyprland is asked whether it worked.

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Write,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process};

use crate::{
    guard,
    hyprland::{Error, Hyprland},
};

/// How often the watch looks. Unlocking takes hyprlock longer than this.
const LOOK: Duration = Duration::from_millis(250);
const LOCK_SCREEN: &str = "hyprlock";
/// How many lock screens to start before giving up.
const TRIES: u32 = 2;
const TIMES: Times = Times {
    // hyprlock waits up to two seconds for its pictures before it locks.
    complete: Duration::from_secs(4),
    appear: Duration::from_secs(1),
    look: Duration::from_millis(50),
};

/// Remembers whether the desktop was locked at any time during a session. Whoever has
/// unlocked it then did that from far away, and nobody may be sitting in front of it.
///
/// Dropping it locks the desktop again if needed. It must be dropped after the virtual
/// display.
pub struct LockWatch {
    hyprland: Hyprland,
    was: Arc<AtomicBool>,
    watch: Option<(Sender<()>, JoinHandle<()>)>,
    locking: Option<JoinHandle<()>>,
    helper: File,
    report: Box<dyn Fn(Result<bool, Error>)>,
}

impl LockWatch {
    /// `can_unlock` says whether the client can use the keyboard. `helper` comes from
    /// [`guard::Guard::line`]. `report` hears at the end whether a lock screen had to be
    /// started, or why the desktop may be open.
    pub fn start(
        hyprland: &Hyprland,
        can_unlock: bool,
        helper: File,
        report: impl Fn(Result<bool, Error>) + 'static,
    ) -> Result<Self, Error> {
        let was = Arc::new(AtomicBool::new(false));
        let mut watch = None;
        if can_unlock {
            let mut look = {
                let (hyprland, was) = (hyprland.clone(), Arc::clone(&was));
                let mut helper = helper.try_clone()?;
                move || {
                    if !was.load(Ordering::Relaxed) && hyprland.is_locked()? {
                        was.store(true, Ordering::Relaxed);
                        // Without the helper, nothing can be done after a crash anyway.
                        let _ = helper.write_all(&[guard::LOCK_AGAIN]);
                    }
                    Ok::<_, Error>(())
                }
            };
            look()?;
            let (stop, stopped) = mpsc::channel();
            let thread = thread::Builder::new().name("lock".into()).spawn(move || {
                while stopped.recv_timeout(LOOK) == Err(RecvTimeoutError::Timeout) {
                    // Hyprland may just be busy.
                    let _ = look();
                }
            })?;
            watch = Some((stop, thread));
        }
        Ok(Self {
            hyprland: hyprland.clone(),
            was,
            watch,
            locking: None,
            helper,
            report: Box::new(report),
        })
    }

    /// Locks the desktop now, without waiting for it, because the client wants that.
    /// `done` hears whether it worked. If the client leaves before that, dropping this
    /// sees to it.
    pub fn lock(
        &mut self,
        done: impl FnOnce(Result<(), Error>) + Send + 'static,
    ) -> Result<(), Error> {
        if self.locking.as_ref().is_some_and(|l| !l.is_finished()) {
            return Ok(());
        }
        self.was.store(true, Ordering::Relaxed);
        let _ = self.helper.write_all(&[guard::LOCK_AGAIN]);
        let hyprland = self.hyprland.clone();
        let thread = thread::Builder::new().name("locking".into());
        self.locking = Some(thread.spawn(move || done(settle(&hyprland, true).map(drop)))?);
        Ok(())
    }
}

/// Whether the desktop is surely not locked.
pub fn is_open(hyprland: &Hyprland) -> bool {
    matches!(hyprland.is_locked(), Ok(false))
}

/// Whether there is a lock screen to start.
pub fn is_installed() -> bool {
    std::env::var_os("PATH").is_some_and(|path| has_lock_screen(&path))
}

fn has_lock_screen(path: &OsStr) -> bool {
    std::env::split_paths(path).any(|dir| dir.join(LOCK_SCREEN).is_file())
}

impl Drop for LockWatch {
    fn drop(&mut self) {
        if let Some((stop, thread)) = self.watch.take() {
            // It must not see the lock that starts below.
            drop(stop);
            let _ = thread.join();
        }
        // Two at once would end each other's lock screens.
        if let Some(locking) = self.locking.take() {
            let _ = locking.join();
        }
        (self.report)(settle(&self.hyprland, self.was.load(Ordering::Relaxed)));
        // Only now, so that the helper goes on if the host is killed before.
        let _ = self.helper.write_all(&[guard::DONE]);
    }
}

/// Makes sure that the desktop is locked if `due`, or if a lock screen is starting. Returns
/// whether it had to start one. The virtual display must be gone.
pub(crate) fn settle(hyprland: &Hyprland, due: bool) -> Result<bool, Error> {
    settle_with(hyprland, due, &TIMES)
}

struct Times {
    /// Until a lock screen that runs has locked the desktop. Later ones get more, because
    /// the computer may just be slow.
    complete: Duration,
    /// Until one that was started runs.
    appear: Duration,
    look: Duration,
}

/// What this needs from the desktop.
trait Desktop {
    fn is_locked(&self) -> Result<bool, Error>;
    /// The lock screens that run on this desktop.
    fn lock_screens(&self) -> Vec<Pid>;
    fn start_lock_screen(&self) -> Result<(), Error>;
    fn kill(&self, lock_screen: Pid);
}

fn settle_with(desktop: &impl Desktop, mut due: bool, times: &Times) -> Result<bool, Error> {
    let mut started = 0;
    loop {
        // One that runs is starting, stuck, or fading out after it was unlocked.
        let start = Instant::now();
        let patience = times.complete * (started + 1);
        let stuck = loop {
            let locked = desktop.is_locked();
            if matches!(locked, Ok(true)) {
                return Ok(started > 0);
            }
            let running = desktop.lock_screens();
            if running.is_empty() || start.elapsed() > patience {
                // One that has locked the desktop must not be killed: nobody could unlock
                // it any more. So an error ends this.
                locked?;
                break running;
            }
            thread::sleep(times.look);
        };
        // Somebody wanted it to be locked.
        due |= !stuck.is_empty();
        if !due {
            return Ok(false);
        }
        if started == TRIES {
            // The last one goes on, because it may still lock the desktop.
            return Err(Error::NotLocked);
        }
        // Finding them took a moment.
        if !stuck.is_empty() && desktop.is_locked()? {
            return Ok(started > 0);
        }
        for lock_screen in stuck {
            desktop.kill(lock_screen);
        }
        wait(times, || desktop.lock_screens().is_empty());
        desktop.start_lock_screen()?;
        started += 1;
        wait(times, || !desktop.lock_screens().is_empty());
    }
}

fn wait(times: &Times, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() && start.elapsed() < times.appear {
        thread::sleep(times.look);
    }
}

impl Desktop for Hyprland {
    fn is_locked(&self) -> Result<bool, Error> {
        self.is_locked()
    }

    fn lock_screens(&self) -> Vec<Pid> {
        let Ok(all) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        all.filter_map(|entry| {
            let entry = entry.ok()?;
            let pid = Pid::from_raw(entry.file_name().to_str()?.parse().ok()?)?;
            let name = fs::read(entry.path().join("comm")).ok()?;
            // Other users' programs do not show their environment.
            let is_ours = name == b"hyprlock\n"
                && self.is_named_in(&fs::read(entry.path().join("environ")).ok()?);
            is_ours.then_some(pid)
        })
        .collect()
    }

    fn start_lock_screen(&self) -> Result<(), Error> {
        self.start_program(LOCK_SCREEN)
    }

    fn kill(&self, lock_screen: Pid) {
        // It may have ended by itself.
        let _ = kill_process(lock_screen, Signal::KILL);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn a_lock_screen_is_found_in_any_folder() {
        let dir = std::env::temp_dir().join(format!("flow-lock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = std::env::join_paths(["/nowhere".as_ref(), dir.as_path()]).unwrap();
        assert!(!has_lock_screen(&path));
        fs::write(dir.join(LOCK_SCREEN), "").unwrap();
        assert!(has_lock_screen(&path));
        fs::remove_dir_all(dir).unwrap();
    }

    const FAST: Times = Times {
        complete: Duration::from_millis(40),
        appear: Duration::from_millis(5),
        look: Duration::from_millis(1),
    };

    /// What the lock screens do, one after the other.
    #[derive(Clone, Copy, PartialEq)]
    enum Does {
        Locks,
        /// Runs, but never locks.
        Hangs,
        /// Locks right after Flow has given up on it.
        LocksWhenFound,
        /// Is gone after some looks.
        Ends,
    }

    struct Fake {
        next: RefCell<Vec<Does>>,
        runs: Cell<Option<(Does, u32)>>,
        started: Cell<u32>,
        killed: Cell<u32>,
        silent: bool,
        since: Instant,
        late: Cell<bool>,
    }

    impl Fake {
        fn new(runs: Option<Does>, next: &[Does]) -> Self {
            Self {
                next: RefCell::new(next.to_vec()),
                runs: Cell::new(runs.map(|does| (does, 0))),
                started: Cell::new(0),
                killed: Cell::new(0),
                silent: false,
                since: Instant::now(),
                late: Cell::new(false),
            }
        }

        fn counts(&self) -> (u32, u32) {
            (self.started.get(), self.killed.get())
        }
    }

    impl Desktop for Fake {
        fn is_locked(&self) -> Result<bool, Error> {
            if self.silent {
                return Err(Error::ReplyTooLong);
            }
            let Some((does, looks)) = self.runs.get() else {
                return Ok(false);
            };
            self.runs.set(Some((does, looks + 1)));
            if does == Does::Ends && looks > 3 {
                self.runs.set(None);
            }
            Ok(match does {
                Does::Locks => looks > 3,
                Does::LocksWhenFound => self.late.get(),
                Does::Hangs | Does::Ends => false,
            })
        }

        fn lock_screens(&self) -> Vec<Pid> {
            self.late.set(self.since.elapsed() > FAST.complete);
            self.runs.get().map(|_| Pid::INIT).into_iter().collect()
        }

        fn start_lock_screen(&self) -> Result<(), Error> {
            assert!(self.runs.get().is_none(), "two at once");
            self.started.set(self.started.get() + 1);
            let mut next = self.next.borrow_mut();
            self.runs
                .set((!next.is_empty()).then(|| (next.remove(0), 0)));
            Ok(())
        }

        fn kill(&self, _: Pid) {
            self.killed.set(self.killed.get() + 1);
            self.runs.set(None);
        }
    }

    #[test]
    fn an_open_desktop_is_only_locked_when_due() {
        let fake = Fake::new(None, &[Does::Locks]);
        assert!(!settle_with(&fake, false, &FAST).unwrap());
        assert_eq!(fake.counts(), (0, 0));
        assert!(settle_with(&fake, true, &FAST).unwrap());
        assert_eq!(fake.counts(), (1, 0));
    }

    #[test]
    fn a_lock_screen_that_works_is_left_alone() {
        for due in [false, true] {
            let fake = Fake::new(Some(Does::Locks), &[]);
            assert!(!settle_with(&fake, due, &FAST).unwrap());
            assert_eq!(fake.counts(), (0, 0));
        }
    }

    #[test]
    fn a_stuck_lock_screen_is_replaced() {
        for due in [false, true] {
            let fake = Fake::new(Some(Does::Hangs), &[Does::Hangs, Does::Locks]);
            assert!(settle_with(&fake, due, &FAST).unwrap());
            assert_eq!(fake.counts(), (2, 2));
        }
    }

    #[test]
    fn the_last_lock_screen_is_never_killed() {
        let fake = Fake::new(Some(Does::Hangs), &[Does::Hangs; TRIES as usize]);
        let result = settle_with(&fake, false, &FAST);
        assert!(matches!(result, Err(Error::NotLocked)));
        assert_eq!(fake.counts(), (TRIES, TRIES));
        assert!(fake.runs.get().is_some());
    }

    #[test]
    fn one_that_locks_at_the_last_moment_is_not_killed() {
        let fake = Fake::new(Some(Does::LocksWhenFound), &[]);
        assert!(!settle_with(&fake, true, &FAST).unwrap());
        assert_eq!(fake.counts(), (0, 0));
    }

    #[test]
    fn one_that_fades_out_is_waited_for() {
        let fake = Fake::new(Some(Does::Ends), &[Does::Locks]);
        assert!(settle_with(&fake, true, &FAST).unwrap());
        assert_eq!(fake.counts(), (1, 0));
        let fake = Fake::new(Some(Does::Ends), &[]);
        assert!(!settle_with(&fake, false, &FAST).unwrap());
        assert_eq!(fake.counts(), (0, 0));
    }

    #[test]
    fn it_gives_up_with_an_error() {
        // As if hyprlock was not installed.
        let fake = Fake::new(None, &[]);
        let result = settle_with(&fake, true, &FAST);
        assert!(matches!(result, Err(Error::NotLocked)));
        assert_eq!(fake.counts(), (TRIES, 0));
    }

    #[test]
    fn nothing_is_killed_while_hyprland_is_silent() {
        let fake = Fake {
            silent: true,
            ..Fake::new(Some(Does::Hangs), &[])
        };
        assert!(settle_with(&fake, true, &FAST).is_err());
        assert_eq!(fake.counts(), (0, 0));
    }
}
