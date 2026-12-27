//! Catches the shortcuts that Windows would keep, such as the Windows key and Alt+Tab.

use std::{
    collections::BTreeSet,
    io,
    sync::{Mutex, MutexGuard, PoisonError},
};

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::{
            KeyboardAndMouse::{
                GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_F4, VK_LWIN, VK_MENU,
                VK_RWIN, VK_SPACE, VK_TAB,
            },
            RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices,
        },
        WindowsAndMessaging::{
            CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_UP,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
        },
    },
};

use crate::error::Error;

type Press = Box<dyn Fn(u16, bool) + Send>;

/// Windows calls the hook without telling whose it is, so there is one for the program.
struct Caught {
    press: Option<Press>,
    held: BTreeSet<u16>,
}

static CAUGHT: Mutex<Caught> = Mutex::new(Caught {
    press: None,
    held: BTreeSet::new(),
});

fn caught() -> MutexGuard<'static, Caught> {
    CAUGHT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Catches shortcuts until it is dropped. Only one can exist at a time.
pub struct Shortcuts(HHOOK);

impl Shortcuts {
    /// `press` gets the key's number on Linux and whether it is down. It must be quick.
    /// Has to be called on a thread that handles window messages, and dropped there.
    pub fn catch(press: impl Fn(u16, bool) + Send + 'static) -> Result<Self, Error> {
        stop_raw_keyboard()?;
        *caught() = Caught {
            press: Some(Box::new(press)),
            held: BTreeSet::new(),
        };
        // SAFETY: `hook` has the right type and lives as long as the program.
        let hook = unsafe {
            let program = GetModuleHandleW(None).map_err(io::Error::from)?;
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), Some(program.into()), 0)
                .map_err(io::Error::from)?
        };
        Ok(Self(hook))
    }
}

/// Windows does not call the hook while a window of this program is in front, if the program
/// also reads the keyboard as a raw device. The window library asks for that, but its
/// ordinary key events do not need it. Mice stay as they are.
fn stop_raw_keyboard() -> Result<(), Error> {
    let keyboard = RAWINPUTDEVICE {
        // Generic desktop controls, and there the keyboard, from the USB HID usage tables.
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: RIDEV_REMOVE,
        // Has to be empty for this.
        hwndTarget: HWND::default(),
    };
    // SAFETY: the size is the one of the structure.
    unsafe { RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32) }
        .map_err(io::Error::from)?;
    Ok(())
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        // SAFETY: the hook is ours and is removed once.
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
        let mut caught = caught();
        let held = std::mem::take(&mut caught.held);
        if let Some(press) = caught.press.take() {
            held.into_iter().for_each(|key| press(key, false));
        }
    }
}

/// The key's number on Linux, if Windows would act on it instead of the window.
fn wanted(key: VIRTUAL_KEY, alt: bool, control: bool) -> Option<u16> {
    match key {
        VK_LWIN => Some(125),
        VK_RWIN => Some(126),
        VK_TAB if alt => Some(15),
        VK_ESCAPE if alt || control => Some(1),
        VK_SPACE if alt => Some(57),
        VK_F4 if alt => Some(62),
        _ => None,
    }
}

/// Whether the key was caught, so that nobody else should get it.
fn handle(key: VIRTUAL_KEY, down: bool, alt: bool, control: bool) -> bool {
    let mut caught = caught();
    // What was caught when it was pressed is also ours when it is released.
    let number = match (down, wanted(key, true, true)) {
        (true, _) => wanted(key, alt, control),
        (false, number) => number.filter(|number| caught.held.contains(number)),
    };
    let Some(number) = number else {
        return false;
    };
    let new = match down {
        true => caught.held.insert(number),
        false => caught.held.remove(&number),
    };
    if let Some(press) = caught.press.as_ref().filter(|_| new) {
        press(number, down);
    }
    caught.press.is_some()
}

unsafe extern "system" fn hook(code: i32, message: WPARAM, about: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: with this code, Windows passes a pointer to this structure.
        let key = unsafe { &*(about.0 as *const KBDLLHOOKSTRUCT) };
        // SAFETY: only reads the state of keys.
        let held = |key: VIRTUAL_KEY| unsafe { GetAsyncKeyState(key.0.into()) } < 0;
        let alt = key.flags.contains(LLKHF_ALTDOWN) || held(VK_MENU);
        let down = !key.flags.contains(LLKHF_UP);
        if handle(VIRTUAL_KEY(key.vkCode as u16), down, alt, held(VK_CONTROL)) {
            return LRESULT(1);
        }
    }
    // SAFETY: passes on what Windows gave us.
    unsafe { CallNextHookEx(None, code, message, about) }
}
