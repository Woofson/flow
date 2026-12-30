//! The icon of the host next to the clock, and messages when nobody sees a terminal.

use std::{
    cell::RefCell,
    os::windows::process::CommandExt,
    process::Command,
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use flow_core::{
    logo::icon,
    tray::{Choice, Status},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{CreateBitmap, DeleteObject},
        System::{
            Console::{
                FreeConsole, GetConsoleMode, GetConsoleProcessList, GetStdHandle, STD_ERROR_HANDLE,
                STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
            },
            LibraryLoader::GetModuleHandleW,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NIM_SETVERSION, NIN_SELECT, NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4,
                NOTIFYICONDATAW, NOTIFYICONDATAW_0, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, ChangeWindowMessageFilterEx, CreateIconIndirect, CreatePopupMenu,
                CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
                DispatchMessageW, EndMenu, GetMessageW, GetSystemMetrics, HICON, ICONINFO, IDNO,
                IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK,
                MB_SETFOREGROUND, MB_YESNOCANCEL, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE, MF_GRAYED,
                MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW, MessageBoxW, PostMessageW,
                PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
                SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
                WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_NULL, WNDCLASSW, WS_POPUP,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

use crate::{
    Error,
    menu::{Entry, HOST},
};

// From the Windows documentation, "Process Creation Flags".
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows says that something happened to the icon.
const CLICKED: u32 = WM_APP + 1;
/// There is a new status.
const NEWS: u32 = WM_APP + 2;
/// `CLICKED`, passed on to the loop that waits for messages.
const OPEN_MENU: u32 = WM_APP + 3;
/// From the documentation of `NIN_KEYSELECT`: `NIN_SELECT` with this bit.
const WITH_KEYBOARD: u32 = 1;

struct Tray {
    status: Arc<Mutex<Status>>,
    /// Without a client, and with one.
    icons: [Icon; 2],
    /// Windows sends this when there is a new, empty bar.
    new_bar: u32,
}

thread_local! {
    /// Windows calls the window's procedure on the thread that made the window.
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Shows the icon until `next` has nothing new to show any more. `choose` hears what the
/// user picks from the menu. Without a bar, it waits for one.
pub fn run(
    mut next: impl FnMut() -> Option<Status> + Send + 'static,
    choose: impl Fn(Choice) + 'static,
) -> Result<(), Error> {
    let failed = |e| Error::Graphics("show the icon", e);
    let status = Arc::new(Mutex::new(Status::Waiting));
    // Its menu and its size are in real pixels, whatever scaling the desktop uses.
    // SAFETY: takes no pointers.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: takes no pointers.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 256);
    let icons = [
        Icon::new(size, false).map_err(failed)?,
        Icon::new(size, true).map_err(failed)?,
    ];
    // SAFETY: the name is a constant.
    let new_bar = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let window = Window::new(new_bar).map_err(failed)?;
    TRAY.set(Some(Tray {
        status: Arc::clone(&status),
        icons,
        new_bar,
    }));
    add(window.0);

    let address = window.0.0 as usize;
    thread::Builder::new()
        .name("icon-news".into())
        .spawn(move || {
            let send = |message| {
                // SAFETY: takes no pointers to memory. If the window is gone, nothing happens.
                let _ = unsafe {
                    PostMessageW(Some(HWND(address as _)), message, WPARAM(0), LPARAM(0))
                };
            };
            while let Some(new) = next() {
                *status.lock().unwrap_or_else(PoisonError::into_inner) = new;
                send(NEWS);
            }
            send(WM_CLOSE);
        })?;

    let mut message = MSG::default();
    // SAFETY: the message is valid for writing, and used only after that.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if message.message == OPEN_MENU && message.hwnd == window.0 {
            if let Some(choice) = clicked(window.0, message.wParam, message.lParam) {
                choose(choice);
            }
            continue;
        }
        // SAFETY: Windows has just filled in the message.
        unsafe { DispatchMessageW(&message) };
    }
    change(window.0, NIM_DELETE);
    TRAY.set(None);
    Ok(())
}

/// What to show now, and with which picture.
fn look() -> Option<(Status, HICON)> {
    TRAY.with_borrow(|tray| {
        let tray = tray.as_ref()?;
        let status = tray.status.lock().unwrap_or_else(PoisonError::into_inner);
        let icon = &tray.icons[usize::from(status.is_connected())];
        Some((status.clone(), icon.0))
    })
}

/// Tells the bar about the icon. Returns false if there is no bar.
fn change(window: HWND, what: NOTIFY_ICON_MESSAGE) -> bool {
    let Some((status, icon)) = look() else {
        return false;
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: CLICKED,
        hIcon: icon,
        Anonymous: NOTIFYICONDATAW_0 {
            uVersion: NOTIFYICON_VERSION_4,
        },
        ..Default::default()
    };
    let tip = format!("Remote Host\n{}", status.text());
    // The last place stays zero, which ends the text.
    let room = data.szTip.len() - 1;
    for (to, from) in data.szTip[..room].iter_mut().zip(tip.encode_utf16()) {
        *to = from;
    }
    // SAFETY: the structure has the size that it says, and window and icon are ours.
    unsafe { Shell_NotifyIconW(what, &data) }.as_bool()
}

fn add(window: HWND) {
    // Without a bar, `TaskbarCreated` comes later.
    if change(window, NIM_ADD) {
        change(window, NIM_SETVERSION);
    }
}

/// Opens the menu if this was a click. In version 4, `about` says what happened, and
/// `place` where.
fn clicked(window: HWND, place: WPARAM, about: LPARAM) -> Option<Choice> {
    let event = about.0 as u32 & 0xffff;
    if ![WM_CONTEXTMENU, NIN_SELECT, NIN_SELECT | WITH_KEYBOARD].contains(&event) {
        return None;
    }
    // Both are signed: screens can be left of the main one, or above it.
    let (x, y) = (place.0 as u16 as i16, (place.0 >> 16) as u16 as i16);
    let (status, _) = look()?;
    // SAFETY: the menu is ours until it is destroyed, and the texts outlive the calls.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        // One of these would underline the next letter.
        let text = HSTRING::from(status.text().replace('&', "&&"));
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &text);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (number, choice) in (1..).zip(Choice::ALL) {
            let can = choice != Choice::Disconnect || status.is_connected();
            let flags = if can {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let _ = AppendMenuW(menu, flags, number, &HSTRING::from(choice.text()));
        }
        // From the documentation of `TrackPopupMenu`: without these two, the menu of such
        // an icon stays when the user clicks somewhere else.
        let _ = SetForegroundWindow(window);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let picked = TrackPopupMenu(menu, flags, x.into(), y.into(), None, window, None);
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let index = usize::try_from(picked.0).ok()?.checked_sub(1)?;
        Choice::ALL.get(index).copied()
    }
}

extern "system" fn window_procedure(w: HWND, message: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    let new_bar = TRAY.with_borrow(|tray| tray.as_ref().map(|tray| tray.new_bar));
    match message {
        NEWS => {
            change(w, NIM_MODIFY);
        }
        // Windows calls this directly and waits, so the menu opens later, from the loop.
        // SAFETY: takes no pointers to memory.
        CLICKED => unsafe {
            let _ = PostMessageW(Some(w), OPEN_MENU, a, b);
        },
        // SAFETY: take no pointers. An open menu would keep the program.
        WM_CLOSE => unsafe {
            let _ = EndMenu();
            PostQuitMessage(0);
        },
        _ if Some(message) == new_bar => add(w),
        // SAFETY: passes on what Windows gave us.
        _ => return unsafe { DefWindowProcW(w, message, a, b) },
    }
    LRESULT(0)
}

/// Never shown. It is there to get messages.
struct Window(HWND);

impl Window {
    fn new(new_bar: u32) -> windows::core::Result<Self> {
        // SAFETY: the class name is a constant, and the class outlives the window
        // because it is never unregistered.
        let window = unsafe {
            let instance = GetModuleHandleW(None)?.into();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: instance,
                lpszClassName: w!("remote-host-icon"),
                ..Default::default()
            });
            Self(CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("remote-host-icon"),
                w!("Remote Host"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?)
        };
        // The bar has fewer rights than the host, and Windows holds back its messages.
        for message in [CLICKED, new_bar] {
            // SAFETY: the window is ours, and there is no structure to fill in.
            unsafe { ChangeWindowMessageFilterEx(window.0, message, MSGFLT_ALLOW, None) }?;
        }
        Ok(window)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this thread and is not used after this.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct Icon(HICON);

impl Icon {
    fn new(size: i32, lit: bool) -> windows::core::Result<Self> {
        let mut bytes = icon(size as usize, lit);
        for pixel in bytes.as_chunks_mut::<4>().0 {
            // Windows wants blue first.
            pixel.swap(0, 2);
        }
        // One bit per pixel, in rows of whole 16 bits. Not used, because the picture itself
        // says what is solid, but it has to be there.
        let mask = vec![0_u8; (size as usize).div_ceil(16) * 2 * size as usize];
        // SAFETY: both pictures are as large as the calls say. Windows copies them into the
        // icon, so they can be deleted after that.
        unsafe {
            let colour = CreateBitmap(size, size, 1, 32, Some(bytes.as_ptr().cast()));
            let mask = CreateBitmap(size, size, 1, 1, Some(mask.as_ptr().cast()));
            let made = CreateIconIndirect(&ICONINFO {
                fIcon: true.into(),
                hbmMask: mask,
                hbmColor: colour,
                ..Default::default()
            });
            let _ = DeleteObject(colour.into());
            let _ = DeleteObject(mask.into());
            made.map(Self)
        }
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: the icon is ours, and the bar has its own copy.
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

/// Ctrl+C in a terminal does not end this program too.
pub fn keep_apart(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

/// Whether Windows opened a terminal for this program alone, and nobody works in it.
pub fn is_alone_in_terminal() -> bool {
    let mut programs = [0; 2];
    // SAFETY: the list is valid for writing, and its length goes along.
    unsafe { GetConsoleProcessList(&mut programs) == 1 }
}

/// Closes the terminal window that Windows opened for this program alone.
pub fn leave_terminal() {
    // SAFETY: `mode` is valid for writing. What belongs to the terminal is not used after
    // this: programs that the host starts would get it too, and Windows refuses that.
    unsafe {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let mut mode = Default::default();
            if GetStdHandle(which).is_ok_and(|h| GetConsoleMode(h, &mut mode).is_ok()) {
                let _ = SetStdHandle(which, HANDLE::default());
            }
        }
        let _ = FreeConsole();
    }
}

/// Shows a message of this program on the desktop, and waits until the user has closed it.
pub fn tell(who: Entry, text: &str) -> Result<(), Error> {
    message(who, text, MB_OK | MB_ICONERROR).map(drop)
}

/// The same, but nothing is wrong.
pub fn inform(text: &str) -> Result<(), Error> {
    message(HOST, text, MB_OK | MB_ICONINFORMATION).map(drop)
}

/// Yes or no, or `None` if the user wants neither. No is what comes first.
pub fn ask(text: &str) -> Result<Option<bool>, Error> {
    let answer = message(HOST, text, MB_YESNOCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2)?;
    Ok(match answer {
        IDYES => Some(true),
        IDNO => Some(false),
        _ => None,
    })
}

fn message(who: Entry, text: &str, style: MESSAGEBOX_STYLE) -> Result<MESSAGEBOX_RESULT, Error> {
    let style = style | MB_SETFOREGROUND;
    // SAFETY: both texts outlive the call.
    let answer =
        unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(who.name), style) };
    if answer.0 == 0 {
        let e = windows::core::Error::from_thread();
        return Err(Error::Graphics("show a message", e));
    }
    Ok(answer)
}
