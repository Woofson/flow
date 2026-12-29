//! The mouse and keyboard that clients use.
//!
//! Windows does what a program says with them. It keeps the keys held when that program is
//! killed, so the helper that restores the screens lets go of them too.

use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use flow_core::input::Controls;
use flow_proto::input::Button;
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
        KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC_EX,
        MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
        MOUSEEVENTF_XUP, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VK_CONTROL,
        VK_LBUTTON, VK_MBUTTON, VK_MENU, VK_PAUSE, VK_RBUTTON, VK_SHIFT, VK_XBUTTON1, VK_XBUTTON2,
    },
    WindowsAndMessaging::{
        SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        SystemParametersInfoW, XBUTTON1, XBUTTON2,
    },
};

use crate::{
    codes::{EXTENDED, scan_code},
    desktop,
    gpu::Gpu,
    system::now,
    typematic::Typematic,
};

/// Linux's number for the Pause key.
const PAUSE: u16 = 119;

/// When the client last moved the mouse, for the thread that watches the pointer.
#[derive(Clone, Default)]
pub struct LastMove(Arc<AtomicU64>);

impl LastMove {
    fn set(&self, now: Duration) {
        self.0.store(now.as_micros() as u64, Ordering::Relaxed);
    }

    pub(crate) fn get(&self) -> Option<Duration> {
        let at = self.0.load(Ordering::Relaxed);
        (at > 0).then(|| Duration::from_micros(at))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Held {
    Key(u16),
    Button(Button),
}

/// The size of the main screen, which can change while the mouse is in use.
#[derive(Clone, Default)]
pub struct ScreenSize(Arc<AtomicU64>);

impl ScreenSize {
    pub fn set(&self, gpu: &Gpu) {
        let (width, height) = gpu.size();
        let both = u64::from(width) << 32 | u64::from(height);
        self.0.store(both, Ordering::Relaxed);
    }

    fn get(&self) -> (u32, u32) {
        let both = self.0.load(Ordering::Relaxed);
        ((both >> 32) as u32, both as u32)
    }
}

/// The mouse on one screen, and the keyboard.
pub struct DesktopControls {
    /// The thread that uses this belongs to the right desktop.
    entered: bool,
    size: ScreenSize,
    /// Parts of a pixel that the mouse did not move yet.
    rest: (f64, f64),
    /// Windows did not let us release these, for example because the computer was locked.
    owed: Vec<Held>,
    last_move: LastMove,
    typematic: Typematic,
}

impl DesktopControls {
    /// The screen has to be the main one, which it is if it is the only one.
    pub fn new(gpu: &Gpu) -> Self {
        let size = ScreenSize::default();
        size.set(gpu);
        Self {
            entered: false,
            size,
            rest: (0.0, 0.0),
            owed: Vec::new(),
            last_move: LastMove::default(),
            typematic: keyboard_settings(),
        }
    }

    /// To be set when the screen gets another size.
    pub fn size(&self) -> ScreenSize {
        self.size.clone()
    }

    pub fn last_move(&self) -> LastMove {
        self.last_move.clone()
    }

    /// While the computer is locked or asks for permission, Windows takes nothing from us.
    /// That passes, so it is not an error, but nothing may stay held because of it.
    fn change(&mut self, held: Held, down: bool) {
        self.owed.retain(|owed| *owed != held);
        self.pay();
        if !send(held.input(down)) && !down {
            self.owed.push(held);
        }
    }

    fn pay(&mut self) {
        self.owed.retain(|held| !send(held.input(false)));
    }

    fn mouse(&mut self, x: i32, y: i32, flags: MOUSE_EVENT_FLAGS) {
        self.pay();
        self.last_move.set(now());
        send(mouse(x, y, 0, MOUSEEVENTF_MOVE | flags));
    }
}

impl Controls for DesktopControls {
    type Error = Infallible;

    fn key(&mut self, code: u16, down: bool) -> Result<(), Infallible> {
        if code == PAUSE || scan_code(code).is_some() {
            self.change(Held::Key(code), down);
            // Pause is the one key that keyboards do not repeat.
            if code != PAUSE {
                self.typematic.key(code, down, now());
            }
        }
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), Infallible> {
        self.change(Held::Button(button), down);
        Ok(())
    }

    fn wheel(&mut self, x: i16, y: i16) -> Result<(), Infallible> {
        // Windows counts up as positive, and right.
        for (steps, flags) in [
            (x.into(), MOUSEEVENTF_HWHEEL),
            (-i32::from(y), MOUSEEVENTF_WHEEL),
        ] {
            if steps != 0 {
                send(mouse(0, 0, steps, flags));
            }
        }
        Ok(())
    }

    fn move_to(&mut self, x: u16, y: u16) -> Result<(), Infallible> {
        self.rest = (0.0, 0.0);
        let (width, height) = self.size.get();
        let (x, y) = (absolute(x, width), absolute(y, height));
        self.mouse(x, y, MOUSEEVENTF_ABSOLUTE);
        Ok(())
    }

    fn move_by(&mut self, x: f64, y: f64) -> Result<(), Infallible> {
        let (x, y) = (whole(&mut self.rest.0, x), whole(&mut self.rest.1, y));
        if (x, y) != (0, 0) {
            self.mouse(x, y, MOUSE_EVENT_FLAGS(0));
        }
        Ok(())
    }

    fn repeat(&mut self) -> Result<Option<Duration>, Infallible> {
        // This is the first call on the thread that does all the others.
        if !self.entered {
            self.entered = true;
            desktop::follow();
        }
        self.pay();
        let now = now();
        if let Some(code) = self.typematic.due(now) {
            send(Held::Key(code).input(true));
        }
        Ok(self.typematic.next(now))
    }
}

/// How this computer's user wants keys to repeat.
fn keyboard_settings() -> Typematic {
    let ask = |what, usual: u32| {
        let mut value = usual;
        // SAFETY: both settings are a 32-bit number, and `value` is valid for writing.
        let asked = unsafe {
            SystemParametersInfoW(
                what,
                0,
                Some((&raw mut value).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        asked.map_or(usual, |()| value)
    };
    Typematic::new(ask(SPI_GETKEYBOARDDELAY, 1), ask(SPI_GETKEYBOARDSPEED, 31))
}

/// Adds to `rest`, takes the whole pixels out, and returns them.
fn whole(rest: &mut f64, by: f64) -> i32 {
    *rest += by;
    let whole = rest.trunc();
    *rest -= whole;
    whole as i32
}

/// The middle of the pixel that a place from 0 to 65535 means, in the parts of the screen
/// that Windows wants: there, 65536 is the whole length.
fn absolute(at: u16, length: u32) -> i32 {
    let last = u64::from(length - 1);
    let pixel = (u64::from(at) * last + 32767) / 65535;
    ((pixel * 65536 + 32768) / u64::from(length)) as i32
}

impl Held {
    fn input(self, down: bool) -> INPUT {
        match self {
            Self::Key(PAUSE) => key(VK_PAUSE, 0x45, down, KEYBD_EVENT_FLAGS(0)),
            Self::Key(code) => {
                let scan = scan_code(code).unwrap_or_default();
                key(VIRTUAL_KEY(0), scan, down, KEYEVENTF_SCANCODE)
            }
            Self::Button(button) => {
                let (press, release, which) = match button {
                    Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                    Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                    Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                    Button::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON1),
                    Button::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, XBUTTON2),
                };
                mouse(0, 0, which.into(), if down { press } else { release })
            }
        }
    }
}

fn key(key: VIRTUAL_KEY, scan: u16, down: bool, mut flags: KEYBD_EVENT_FLAGS) -> INPUT {
    if scan & 0xff00 == EXTENDED {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan & 0xff,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data.cast_unsigned(),
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

/// Whether Windows has taken it.
fn send(input: INPUT) -> bool {
    // SAFETY: the size is the one of the structure.
    unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
}

/// Lets go of every key and button that is held, whoever pressed it. For the time after a
/// host was killed, when nobody knows any more what it had pressed.
pub(crate) fn release_everything() {
    // SAFETY: only reads the state of keys.
    let is_held = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.0.into()) } < 0;
    let buttons = [
        (VK_LBUTTON, Button::Left),
        (VK_RBUTTON, Button::Right),
        (VK_MBUTTON, Button::Middle),
        (VK_XBUTTON1, Button::Back),
        (VK_XBUTTON2, Button::Forward),
    ];
    for (_, button) in buttons.into_iter().filter(|(key, _)| is_held(*key)) {
        send(Held::Button(button).input(false));
    }
    // The left and right ones of these have numbers of their own.
    let both = [VK_SHIFT, VK_CONTROL, VK_MENU];
    let keys = (8..=254).map(VIRTUAL_KEY).filter(|key| !both.contains(key));
    for held in keys.filter(|key| is_held(*key)) {
        // SAFETY: only looks into a table.
        let scan = unsafe { MapVirtualKeyW(held.0.into(), MAPVK_VK_TO_VSC_EX) } as u16;
        send(key(held, scan, false, KEYBD_EVENT_FLAGS(0)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_whole_pixels() {
        // What Windows does with it, by its documentation.
        let pixel =
            |at: u16, length: u32| i64::from(absolute(at, length)) * i64::from(length) / 65536;
        for length in [1, 720, 1080, 1200, 1920, 5120] {
            assert_eq!(pixel(0, length), 0);
            assert_eq!(pixel(65535, length), i64::from(length) - 1);
            for at in 0..length {
                let place = u64::from(at) * 65535 / u64::from((length - 1).max(1));
                let off = pixel(place as u16, length) - i64::from(at);
                assert!((-1..=0).contains(&off), "{at} of {length}: {off}");
            }
        }
    }

    #[test]
    fn slow_movement_adds_up() {
        let mut rest = 0.0;
        let sum: i32 = (0..1000).map(|_| whole(&mut rest, -0.25)).sum();
        assert_eq!(sum, -250);
    }
}
