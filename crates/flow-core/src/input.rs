//! Mouse and keyboard, from the client's window to the host's desktop.

use std::{
    collections::BTreeSet,
    fmt::Display,
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::Duration,
};

use flow_proto::input::{At, Button, Input, Motion, PARTS};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};

use crate::{
    connection::{Datagrams, Error},
    live::Now,
    picture::is_after,
};

/// The highest key number that desktops on Linux understand.
pub const MAX_KEY: u16 = 247;
/// Without a word from the client for this long, everything is released. A held key would
/// go on repeating. The client says something every 200 ms.
const SILENT: Duration = Duration::from_secs(1);
const LOOK: Duration = Duration::from_millis(100);
/// Inputs that can wait for the desktop. People are much slower than this.
pub(crate) const MAX_WAITING: usize = 1024;
/// Some mice report 8000 times per second, and no game needs that many packets.
const APART: Duration = Duration::from_millis(1);
/// The last movement is sent again after these times, in case it was lost.
const AGAIN: [Duration; 2] = [Duration::from_millis(15), Duration::from_millis(60)];

/// The mouse and keyboard that a host pretends to have.
pub trait Controls {
    type Error: Display;

    fn key(&mut self, code: u16, down: bool) -> Result<(), Self::Error>;
    fn button(&mut self, button: Button, down: bool) -> Result<(), Self::Error>;
    /// 120 is one step, to the right or down.
    fn wheel(&mut self, x: i16, y: i16) -> Result<(), Self::Error>;
    /// To a place on the streamed screen, from 0 to 65535 in both directions.
    fn move_to(&mut self, x: u16, y: u16) -> Result<(), Self::Error>;
    /// By this many pixels.
    fn move_by(&mut self, x: f64, y: f64) -> Result<(), Self::Error>;
    /// Repeats the held key if that is due, and returns how long until the next time. Only
    /// for systems that do not repeat keys by themselves.
    fn repeat(&mut self) -> Result<Option<Duration>, Self::Error> {
        Ok(None)
    }
}

/// Something from the client, in the order in which it arrived.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Arrived {
    Input(Input),
    Motion(Motion),
}

/// Knows what is held, so that it can be released.
struct Desk<'a, C: Controls> {
    controls: &'a mut C,
    keys: BTreeSet<u16>,
    buttons: Vec<Button>,
    newest: Option<Motion>,
    moved: (i32, i32),
}

impl<'a, C: Controls> Desk<'a, C> {
    fn new(controls: &'a mut C) -> Self {
        Self {
            controls,
            keys: BTreeSet::new(),
            buttons: Vec::new(),
            newest: None,
            moved: (0, 0),
        }
    }

    fn arrived(&mut self, arrived: Arrived) -> Result<(), C::Error> {
        match arrived {
            Arrived::Motion(motion) => self.motion(motion),
            Arrived::Input(Input::Key { code, down }) => {
                // Pressing what is held, or releasing what is not, would confuse programs.
                let new = match down {
                    true => (1..=MAX_KEY).contains(&code) && self.keys.insert(code),
                    false => self.keys.remove(&code),
                };
                if new {
                    self.controls.key(code, down)?;
                }
                Ok(())
            }
            Arrived::Input(Input::Button {
                button,
                down,
                motion,
            }) => {
                if self.buttons.contains(&button) == down {
                    return self.motion(motion);
                }
                if down {
                    self.buttons.push(button);
                } else {
                    self.buttons.retain(|held| *held != button);
                }
                self.at(motion, |controls| controls.button(button, down))
            }
            Arrived::Input(Input::Wheel { x, y, motion }) => {
                self.at(motion, |controls| controls.wheel(x, y))
            }
            Arrived::Input(Input::ReleaseAll) => self.release_all(),
            Arrived::Input(Input::Unknown(_)) => Ok(()),
        }
    }

    /// Does something where the pointer was for the user. Newer movement can overtake a
    /// click, and then the pointer goes back for a moment.
    fn at(
        &mut self,
        motion: Motion,
        act: impl FnOnce(&mut C) -> Result<(), C::Error>,
    ) -> Result<(), C::Error> {
        let newer = self.newest.filter(|n| is_after(n.number, motion.number));
        let Some(newer) = newer else {
            self.motion(motion)?;
            return act(self.controls);
        };
        if let At::Place { x, y } = motion.at {
            self.controls.move_to(x, y)?;
        }
        let result = act(self.controls);
        if let At::Place { x, y } = newer.at {
            self.controls.move_to(x, y)?;
        }
        result
    }

    fn motion(&mut self, motion: Motion) -> Result<(), C::Error> {
        if self
            .newest
            .is_some_and(|n| !is_after(motion.number, n.number))
        {
            return Ok(());
        }
        self.newest = Some(motion);
        match motion.at {
            At::Place { x, y } => self.controls.move_to(x, y),
            At::Moved { x, y } => {
                let old = std::mem::replace(&mut self.moved, (x, y));
                let by = |new: i32, old: i32| f64::from(new.wrapping_sub(old)) / f64::from(PARTS);
                self.controls.move_by(by(x, old.0), by(y, old.1))
            }
        }
    }

    /// Tries everything, also after an error.
    fn release_all(&mut self) -> Result<(), C::Error> {
        let mut result = Ok(());
        for key in std::mem::take(&mut self.keys) {
            result = result.and(self.controls.key(key, false));
        }
        for button in std::mem::take(&mut self.buttons) {
            result = result.and(self.controls.button(button, false));
        }
        result
    }
}

impl<C: Controls> Drop for Desk<'_, C> {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}

/// When the client was last heard, in microseconds on the host's clock.
#[derive(Clone, Default)]
pub(crate) struct Heard(Arc<AtomicU64>);

impl Heard {
    pub fn set(&self, now: Duration) {
        self.0.store(now.as_micros() as u64, Ordering::Relaxed);
    }

    pub fn get(&self) -> Duration {
        Duration::from_micros(self.0.load(Ordering::Relaxed))
    }

    fn is_long_ago(&self, now: Duration) -> bool {
        now.saturating_sub(self.get()) >= SILENT
    }
}

/// What the client of one session does with its mouse and keyboard.
pub struct Inputs {
    pub(crate) arrived: Receiver<Arrived>,
    pub(crate) heard: Heard,
    pub(crate) now: Now,
}

impl Inputs {
    /// Does it on `controls` until the session ends or `stop` is set. Nothing is held
    /// afterwards, and nothing stays held while the client is silent.
    pub fn run<C: Controls>(&self, controls: &mut C, stop: &AtomicBool) -> Result<(), C::Error> {
        let mut desk = Desk::new(controls);
        loop {
            if stop.load(Ordering::Relaxed) {
                return desk.release_all();
            }
            let next = desk.controls.repeat()?.unwrap_or(LOOK);
            match self.arrived.recv_timeout(next.min(LOOK)) {
                Ok(arrived) => desk.arrived(arrived)?,
                Err(RecvTimeoutError::Timeout) if self.heard.is_long_ago((self.now)()) => {
                    desk.release_all()?;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return desk.release_all(),
            }
        }
    }
}

/// Runs [`Inputs`]. After it is dropped, the client reaches nothing and holds nothing any
/// more, even if the session goes on for a moment.
pub struct InputThread {
    stop: Arc<AtomicBool>,
    done: Receiver<()>,
}

impl InputThread {
    pub fn start<C: Controls + Send + 'static>(
        inputs: Inputs,
        mut controls: C,
        failed: impl FnOnce(C::Error) + Send + 'static,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let (is_done, done) = sync_channel(1);
        thread::Builder::new().name("input".into()).spawn({
            let stop = Arc::clone(&stop);
            move || {
                let result = inputs.run(&mut controls, &stop);
                drop(controls);
                let _ = is_done.send(());
                match result {
                    // Until the session has ended in its own way, somebody has to take what
                    // still arrives. Otherwise it would end because of that.
                    Ok(()) => while inputs.arrived.recv().is_ok() {},
                    Err(error) => failed(error),
                }
            }
        })?;
        Ok(Self { stop, done })
    }
}

impl Drop for InputThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // A desktop that hangs must not keep the host from cleaning up.
        let _ = self.done.recv_timeout(SILENT);
    }
}

/// Passes on what the client sends, until the session or `inputs` ends.
pub(crate) async fn receive(
    datagrams: Datagrams,
    inputs: SyncSender<Arrived>,
    heard: Heard,
    now: Now,
) {
    let keys = async {
        let mut stream = datagrams.accept_input().await?;
        loop {
            let input = stream.next().await?;
            heard.set(now());
            // Losing one of these could leave a key held, so too many end the session.
            if inputs.try_send(Arrived::Input(input)).is_err() {
                return Err::<(), _>(Error::Protocol("too much input"));
            }
        }
    };
    let moves = async {
        loop {
            let datagram = datagrams.receive().await?;
            // A bad packet is a lost one.
            let Ok(motion) = Motion::from_datagram(datagram.as_ref()) else {
                continue;
            };
            heard.set(now());
            if let Err(TrySendError::Disconnected(_)) = inputs.try_send(Arrived::Motion(motion)) {
                return Err::<(), Error>(Error::Protocol("input is not wanted"));
            }
        }
    };
    let _ = tokio::try_join!(keys, moves);
}

struct Mouse {
    number: u32,
    at: At,
    moved: (f64, f64),
}

/// The client's mouse and keyboard. Never waits, so a window can use it directly.
pub struct Hands {
    inputs: mpsc::UnboundedSender<Input>,
    mouse: Mutex<Mouse>,
    motion: watch::Sender<Motion>,
}

/// The other end of [`Hands`], for [`send`].
pub struct Outbox {
    inputs: mpsc::UnboundedReceiver<Input>,
    motion: watch::Receiver<Motion>,
}

impl Hands {
    pub fn new() -> (Self, Outbox) {
        let at = At::Moved { x: 0, y: 0 };
        let (inputs, waiting) = mpsc::unbounded_channel();
        let (motion, newest) = watch::channel(Motion { number: 0, at });
        let hands = Self {
            inputs,
            mouse: Mutex::new(Mouse {
                number: 0,
                at,
                moved: (0.0, 0.0),
            }),
            motion,
        };
        let outbox = Outbox {
            inputs: waiting,
            motion: newest,
        };
        (hands, outbox)
    }

    /// `code` is the key's number on Linux.
    pub fn key(&self, code: u16, down: bool) {
        let _ = self.inputs.send(Input::Key { code, down });
    }

    pub fn button(&self, button: Button, down: bool) {
        let motion = self.newest();
        let _ = self.inputs.send(Input::Button {
            button,
            down,
            motion,
        });
    }

    /// 120 is one step, to the right or down.
    pub fn wheel(&self, x: i16, y: i16) {
        let motion = self.newest();
        let _ = self.inputs.send(Input::Wheel { x, y, motion });
    }

    /// The pointer is here on the picture, from 0 to 1 in both directions.
    pub fn place(&self, x: f64, y: f64) {
        let whole = |v: f64| (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        let (x, y) = (whole(x), whole(y));
        self.change(|_| At::Place { x, y });
    }

    /// The mouse went this many pixels, while a game has it.
    pub fn moved(&self, x: f64, y: f64) {
        self.change(|mouse| {
            // Small parts are kept here, so that slow movement is not lost.
            mouse.moved.0 += x * f64::from(PARTS);
            mouse.moved.1 += y * f64::from(PARTS);
            let whole = |v: f64| (v.round() as i64) as i32;
            At::Moved {
                x: whole(mouse.moved.0),
                y: whole(mouse.moved.1),
            }
        });
    }

    /// The window has lost the keyboard or the mouse.
    pub fn release_all(&self) {
        let _ = self.inputs.send(Input::ReleaseAll);
    }

    fn change(&self, at: impl FnOnce(&mut Mouse) -> At) {
        let mut mouse = self.mouse.lock().unwrap_or_else(PoisonError::into_inner);
        let at = at(&mut mouse);
        if at != mouse.at {
            mouse.at = at;
            mouse.number = mouse.number.wrapping_add(1);
            self.motion.send_replace(Motion {
                number: mouse.number,
                at,
            });
        }
    }

    fn newest(&self) -> Motion {
        let mouse = self.mouse.lock().unwrap_or_else(PoisonError::into_inner);
        Motion {
            number: mouse.number,
            at: mouse.at,
        }
    }
}

/// Sends what the hands do until the connection ends.
pub async fn send(datagrams: Datagrams, outbox: Outbox) -> Result<(), Error> {
    let Outbox {
        mut inputs,
        mut motion,
    } = outbox;
    let keys = async {
        let mut stream = datagrams.open_input().await?;
        while let Some(input) = inputs.recv().await {
            stream.send(&input).await?;
        }
        Ok::<_, Error>(())
    };
    let moves = async {
        while motion.changed().await.is_ok() {
            let newest = *motion.borrow_and_update();
            datagrams.send(newest.to_datagram())?;
            sleep(APART).await;
            for wait in AGAIN {
                if timeout(wait, motion.changed()).await.is_ok() {
                    motion.mark_changed();
                    break;
                }
                datagrams.send(newest.to_datagram())?;
            }
        }
        Ok::<_, Error>(())
    };
    tokio::try_join!(keys, moves).map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::{convert::Infallible, time::Instant};

    use super::*;

    #[derive(Default)]
    struct Fake(Vec<String>);

    impl Controls for Fake {
        type Error = Infallible;

        fn key(&mut self, code: u16, down: bool) -> Result<(), Infallible> {
            self.0.push(format!("key {code} {down}"));
            Ok(())
        }

        fn button(&mut self, button: Button, down: bool) -> Result<(), Infallible> {
            self.0.push(format!("{button:?} {down}"));
            Ok(())
        }

        fn wheel(&mut self, x: i16, y: i16) -> Result<(), Infallible> {
            self.0.push(format!("wheel {x} {y}"));
            Ok(())
        }

        fn move_to(&mut self, x: u16, y: u16) -> Result<(), Infallible> {
            self.0.push(format!("to {x} {y}"));
            Ok(())
        }

        fn move_by(&mut self, x: f64, y: f64) -> Result<(), Infallible> {
            self.0.push(format!("by {x} {y}"));
            Ok(())
        }
    }

    fn after(arrived: &[Arrived]) -> Vec<String> {
        let mut fake = Fake::default();
        let mut desk = Desk::new(&mut fake);
        for one in arrived {
            desk.arrived(*one).unwrap();
        }
        drop(desk);
        fake.0
    }

    fn key(code: u16, down: bool) -> Arrived {
        Arrived::Input(Input::Key { code, down })
    }

    fn moved(number: u32, x: i32, y: i32) -> Motion {
        let at = At::Moved { x, y };
        Motion { number, at }
    }

    #[test]
    fn everything_held_is_released_once() {
        let click = Arrived::Input(Input::Button {
            button: Button::Left,
            down: true,
            motion: moved(0, 0, 0),
        });
        let seen = after(&[key(30, true), key(30, true), key(31, false), click]);
        let expected = [
            "key 30 true",
            "by 0 0",
            "Left true",
            "key 30 false",
            "Left false",
        ];
        assert_eq!(seen, expected);
        let release = Arrived::Input(Input::ReleaseAll);
        let seen = after(&[key(30, true), release, key(30, false)]);
        assert_eq!(seen, ["key 30 true", "key 30 false"]);
    }

    #[test]
    fn keys_that_do_not_exist_are_ignored() {
        assert!(after(&[key(0, true), key(MAX_KEY + 1, true), key(u16::MAX, true)]).is_empty());
    }

    #[test]
    fn lost_and_late_movement_does_not_change_where_it_ends() {
        let motions = [
            moved(u32::MAX, 256, 0),
            // Number 0 is lost, and an old one comes late.
            moved(1, 1024, -512),
            moved(u32::MAX, 256, 0),
        ];
        let seen = after(&motions.map(Arrived::Motion));
        assert_eq!(seen, ["by 1 0", "by 3 -2"]);
        // The sum wraps around.
        let seen =
            after(&[moved(1, i32::MAX, 0), moved(2, i32::MIN + 255, 0)].map(Arrived::Motion));
        assert_eq!(seen[1], "by 1 0");
    }

    #[test]
    fn a_click_lands_where_the_pointer_is() {
        let at = At::Place { x: 7, y: 8 };
        let motion = Motion { number: 5, at };
        let click = Arrived::Input(Input::Button {
            button: Button::Left,
            down: true,
            motion,
        });
        let seen = after(&[click, Arrived::Motion(motion)]);
        assert_eq!(seen, ["to 7 8", "Left true", "Left false"]);
    }

    #[test]
    fn a_click_that_was_overtaken_still_lands_right() {
        let motion = |number, x| {
            let at = At::Place { x, y: 0 };
            Motion { number, at }
        };
        let click = Arrived::Input(Input::Button {
            button: Button::Left,
            down: true,
            motion: motion(1, 10),
        });
        let release = Arrived::Input(Input::ReleaseAll);
        let seen = after(&[Arrived::Motion(motion(2, 20)), click, release]);
        let expected = ["to 20 0", "to 10 0", "Left true", "to 20 0", "Left false"];
        assert_eq!(seen, expected);
    }

    #[test]
    fn slow_movement_adds_up() {
        let (hands, outbox) = Hands::new();
        for _ in 0..1000 {
            hands.moved(0.001, -0.001);
        }
        let at = At::Moved { x: 256, y: -256 };
        assert_eq!(outbox.motion.borrow().at, at);
    }

    #[test]
    fn a_silent_client_holds_nothing() {
        fn now() -> Duration {
            static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            START.get_or_init(Instant::now).elapsed()
        }
        let (sender, arrived) = sync_channel(MAX_WAITING);
        let heard = Heard::default();
        heard.set(now());
        let inputs = Inputs {
            arrived,
            heard,
            now,
        };
        struct Timed(Vec<(bool, Duration)>);
        impl Controls for Timed {
            type Error = Infallible;
            fn key(&mut self, _: u16, down: bool) -> Result<(), Infallible> {
                self.0.push((down, now()));
                Ok(())
            }
            fn button(&mut self, _: Button, _: bool) -> Result<(), Infallible> {
                Ok(())
            }
            fn wheel(&mut self, _: i16, _: i16) -> Result<(), Infallible> {
                Ok(())
            }
            fn move_to(&mut self, _: u16, _: u16) -> Result<(), Infallible> {
                Ok(())
            }
            fn move_by(&mut self, _: f64, _: f64) -> Result<(), Infallible> {
                Ok(())
            }
        }
        sender.send(key(30, true)).unwrap();
        let desk = thread::spawn(move || {
            let mut timed = Timed(Vec::new());
            inputs.run(&mut timed, &AtomicBool::new(false)).unwrap();
            timed.0
        });
        thread::sleep(SILENT * 2);
        drop(sender);
        let seen = desk.join().unwrap();
        assert_eq!(seen.len(), 2);
        let held = seen[1].1 - seen[0].1;
        assert!(!seen[1].0 && held < SILENT + LOOK * 4, "held for {held:?}");
    }
    #[test]
    fn a_stopped_thread_holds_nothing_and_the_session_goes_on() {
        struct Told(SyncSender<bool>);
        impl Controls for Told {
            type Error = Infallible;
            fn key(&mut self, _: u16, down: bool) -> Result<(), Infallible> {
                self.0.send(down).unwrap();
                Ok(())
            }
            fn button(&mut self, _: Button, _: bool) -> Result<(), Infallible> {
                Ok(())
            }
            fn wheel(&mut self, _: i16, _: i16) -> Result<(), Infallible> {
                Ok(())
            }
            fn move_to(&mut self, _: u16, _: u16) -> Result<(), Infallible> {
                Ok(())
            }
            fn move_by(&mut self, _: f64, _: f64) -> Result<(), Infallible> {
                Ok(())
            }
        }
        let (sender, arrived) = sync_channel(1);
        let inputs = Inputs {
            arrived,
            heard: Heard::default(),
            now: || Duration::ZERO,
        };
        let (tell, told) = sync_channel(8);
        let thread = InputThread::start(inputs, Told(tell), |_| ()).unwrap();
        sender.send(key(30, true)).unwrap();
        assert_eq!(told.recv(), Ok(true));
        drop(thread);
        // Released before the drop returned, not some time later.
        assert_eq!(told.try_recv(), Ok(false));
        // More than can wait, so somebody takes it. Nothing of it reaches the desktop.
        for _ in 0..5 {
            sender.send(key(31, true)).unwrap();
        }
        assert!(told.recv().is_err());
    }
}
