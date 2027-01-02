//! Copies text, hears what others copy, and opens links.

use std::{
    ffi::OsString,
    io,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    process::Command,
    ptr, slice,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver},
    },
    thread,
    time::Duration,
};

use flow_proto::clipboard::{Copied, MAX_COPY, Text};

use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, WPARAM},
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
                GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            SystemInformation::GetWindowsDirectoryW,
        },
        UI::{
            Shell::ShellExecuteW,
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
                PostMessageW, SW_SHOWNORMAL, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
                WM_CLIPBOARDUPDATE, WM_TIMER,
            },
        },
    },
    core::{Error, HSTRING, PCWSTR, Result, w},
};

use crate::rights::is_administrator;

/// From the Windows documentation, "Standard Clipboard Formats": UTF-16 with a zero at the end.
const CF_UNICODETEXT: u32 = 13;

/// How often to look whether the clipboard may be used again.
const LOOK: Duration = Duration::from_millis(250);
/// The program that has copied something can take long to hand it out.
const FAREWELL: Duration = Duration::from_secs(1);
/// There is something to do in the thread of the clipboard.
const ORDER: u32 = WM_APP + 1;
const TIMER: usize = 1;

/// What to do with the clipboard of this desktop.
pub struct Rules {
    /// Also tell what was copied before this began.
    pub before: bool,
    /// Whether it may be used now. Asked before anything is read or copied. What others copy while
    /// it may not is never read, and what we should copy waits.
    pub allowed: Box<dyn FnMut() -> bool + Send>,
}

/// Watches the clipboard in a thread of its own, until this is dropped. A text that was copied
/// through this stays there.
pub struct Clipboard {
    orders: Arc<Orders>,
    done: Receiver<()>,
}

struct Orders {
    all: Mutex<All>,
    /// The window of that thread. It can be gone, and then nothing happens.
    window: isize,
}

#[derive(Default)]
struct All {
    /// What we should copy.
    text: Option<Text>,
    stop: bool,
}

impl Orders {
    fn lock(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut All)) {
        change(&mut self.lock());
        let window = Some(HWND(self.window as _));
        // SAFETY: takes no memory of ours.
        let _ = unsafe { PostMessageW(window, ORDER, WPARAM(0), LPARAM(0)) };
    }
}

impl Clipboard {
    /// `changed` hears what others copy, or `None` for what is no text, is secret or may not be
    /// read.
    pub fn start(
        rules: Rules,
        changed: impl FnMut(Option<Copied>) + Send + 'static,
    ) -> io::Result<Self> {
        let (send, started) = mpsc::channel();
        let (is_done, done) = mpsc::channel();
        let thread = thread::Builder::new().name("clipboard".into());
        // A window belongs to the thread that makes it.
        thread.spawn(move || {
            match Listener::new() {
                Ok(listener) => {
                    let orders = Arc::new(Orders {
                        all: Mutex::default(),
                        window: listener.0.0 as isize,
                    });
                    let _ = send.send(Ok(orders.clone()));
                    listener.run(&orders, rules, changed);
                }
                Err(e) => drop(send.send(Err(e))),
            }
            let _ = is_done.send(());
        })?;
        let orders = started.recv().map_err(io::Error::other)??;
        Ok(Self { orders, done })
    }

    /// Copies what it gets, without waiting for that.
    pub fn paste(&self) -> impl Fn(Text) + Send + 'static {
        let orders = self.orders.clone();
        move |text| orders.change(|all| all.text = Some(text))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.orders.change(|all| all.stop = true);
        let _ = self.done.recv_timeout(FAREWELL);
    }
}

/// A window that nobody sees. Windows tells it when somebody copies something.
struct Listener(HWND);

impl Listener {
    fn new() -> Result<Self> {
        let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
        let (class, parent) = (w!("STATIC"), Some(HWND_MESSAGE));
        // SAFETY: the texts outlive the call.
        let window = unsafe {
            CreateWindowExW(
                more, class, None, style, 0, 0, 0, 0, parent, None, None, None,
            )
        }?;
        let listener = Self(window);
        // SAFETY: the window is ours, and it stops listening when it is destroyed.
        unsafe { AddClipboardFormatListener(window) }?;
        Ok(listener)
    }

    /// Until somebody wants it to stop.
    fn run(&self, orders: &Orders, mut rules: Rules, mut changed: impl FnMut(Option<Copied>)) {
        let mut waiting = None;
        if rules.before {
            changed(self.read(&mut rules));
        }
        loop {
            let mut message = MSG::default();
            // SAFETY: `message` is ours. Everything that this needs is posted, so nothing has to
            // be passed on to the window.
            if unsafe { GetMessageW(&mut message, None, 0, 0) }.0 <= 0 {
                return;
            }
            match message.message {
                WM_CLIPBOARDUPDATE if !self.is_owner() => {
                    let copied = self.read(&mut rules);
                    // A program that hangs can hold this up until long after the end, and then
                    // it is no news for whoever comes next.
                    if orders.lock().stop {
                        return;
                    }
                    changed(copied);
                }
                ORDER => {
                    let mut all = orders.lock();
                    if all.stop {
                        return;
                    }
                    if let Some(text) = all.text.take() {
                        waiting = Some(text);
                    }
                }
                WM_TIMER => {}
                _ => continue,
            }
            if let Some(text) = waiting.take()
                && !((rules.allowed)() && copy(self.0.0 as isize, text.as_str()).is_ok())
            {
                // Another program may have the clipboard for long.
                waiting = Some(text);
            }
            // SAFETY: the window is ours. Both only work with its own timers.
            unsafe {
                if waiting.is_some() {
                    SetTimer(Some(self.0), TIMER, LOOK.as_millis() as u32, None);
                } else {
                    let _ = KillTimer(Some(self.0), TIMER);
                }
            }
        }
    }

    /// Whether we have copied what is there now.
    fn is_owner(&self) -> bool {
        // SAFETY: takes no pointers.
        unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == self.0)
    }

    fn read(&self, rules: &mut Rules) -> Option<Copied> {
        if !(rules.allowed)() || open(self.0).is_err() {
            return None;
        }
        let bytes = (!is_secret()).then(text).flatten();
        // SAFETY: it is open, and this thread has opened it.
        let _ = unsafe { CloseClipboard() };
        // Windows may have asked for a password while the other program took its time.
        let bytes = bytes.filter(|_| (rules.allowed)())?;
        plain(&bytes)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: it is ours, and nobody uses it any more.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// From the Windows documentation, "Cloud Clipboard and Clipboard History Formats". The last one
/// is older, and some password managers still use it.
fn is_secret() -> bool {
    let is_there = [
        w!("ExcludeClipboardContentFromMonitorProcessing"),
        w!("Clipboard Viewer Ignore"),
    ];
    let can = [
        w!("CanIncludeInClipboardHistory"),
        w!("CanUploadToCloudClipboard"),
    ];
    let is_no = |name| {
        let value = copied_bytes(number(name)?, 4)?;
        Some(value.len() < 4 || value[..4] == [0; 4])
    };
    is_there.into_iter().any(|name| number(name).is_some())
        || can.into_iter().any(|name| is_no(name) == Some(true))
}

/// The number of this kind of content, if there is some now.
fn number(name: PCWSTR) -> Option<u32> {
    // SAFETY: the name is a text that ends with a zero.
    let number = unsafe { RegisterClipboardFormatW(name) };
    // SAFETY: takes no pointers.
    (number != 0 && unsafe { IsClipboardFormatAvailable(number) }.is_ok()).then_some(number)
}

/// Up to this many bytes of the content of this kind, while the clipboard is open.
fn copied_bytes(kind: u32, most: usize) -> Option<Vec<u8>> {
    // SAFETY: the memory belongs to the clipboard, which is open, and nobody changes it while it
    // is locked. Windows knows how large it is.
    unsafe {
        let memory = HGLOBAL(GetClipboardData(kind).ok()?.0);
        let size = GlobalSize(memory).min(most);
        let place = GlobalLock(memory).cast::<u8>();
        if place.is_null() {
            return None;
        }
        let bytes = slice::from_raw_parts(place, size).to_vec();
        let _ = GlobalUnlock(memory);
        Some(bytes)
    }
}

/// As much as is needed of the text, while the clipboard is open.
fn text() -> Option<Vec<u8>> {
    // SAFETY: takes no pointers.
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.ok()?;
    // Every letter has two bytes here and at least one later, but the ends of lines get shorter.
    copied_bytes(CF_UNICODETEXT, MAX_COPY * 4 + 4)
}

/// Windows ends lines with two letters, and the whole text with a zero.
fn plain(bytes: &[u8]) -> Option<Copied> {
    let (letters, _) = bytes.as_chunks::<2>();
    let letters: Vec<u16> = letters.iter().map(|two| u16::from_le_bytes(*two)).collect();
    let end = letters.iter().position(|letter| *letter == 0);
    let text = String::from_utf16_lossy(&letters[..end.unwrap_or(letters.len())]);
    Copied::new(text.replace("\r\n", "\n"))
}

/// Copies this text for the window with this handle, which has to belong to this thread.
pub fn copy(window: isize, text: &str) -> Result<()> {
    let lines = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let letters: Vec<u16> = lines
        .encode_utf16()
        .filter(|c| *c != 0)
        .chain([0])
        .collect();
    open(HWND(window as _))?;
    let copied = fill(&letters);
    // SAFETY: it is open, and this thread has opened it.
    let closed = unsafe { CloseClipboard() };
    copied.and(closed)
}

/// Opens the clipboard for this window. It has to be closed again.
fn open(window: HWND) -> Result<()> {
    let mut tries = 0;
    // SAFETY: takes no memory of ours.
    while let Err(e) = unsafe { OpenClipboard(Some(window)) } {
        // Another program may have it for a moment.
        tries += 1;
        if tries == 20 {
            return Err(e);
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// While the clipboard is open.
fn fill(letters: &[u16]) -> Result<()> {
    // SAFETY: the new memory has room for all letters, and nobody else knows it yet. It
    // belongs to Windows once `SetClipboardData` has worked, and is freed here if not.
    unsafe {
        EmptyClipboard()?;
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(letters))?;
        let place = GlobalLock(memory);
        if place.is_null() {
            let error = Error::from_thread();
            let _ = GlobalFree(Some(memory));
            return Err(error);
        }
        ptr::copy_nonoverlapping(letters.as_ptr(), place.cast(), letters.len());
        // It also "fails" when nothing has it locked any more.
        let _ = GlobalUnlock(memory);
        if let Err(e) = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))) {
            let _ = GlobalFree(Some(memory));
            return Err(e);
        }
    }
    Ok(())
}

/// Opens this address of the internet in the browser of the user. A browser must not get the rights
/// of an administrator from us, so the desktop opens it then, which has only those of the user.
pub fn open_link(link: &str) -> Result<()> {
    if is_administrator() {
        let mut desktop = Command::new(windows_folder()?.join("explorer.exe"));
        // It says that it failed even if it did not.
        return desktop.arg(link).spawn().map(drop).map_err(Error::from);
    }
    let link = HSTRING::from(link);
    // SAFETY: the texts outlive the call.
    let result = unsafe { ShellExecuteW(None, w!("open"), &link, None, None, SW_SHOWNORMAL) };
    // From its documentation: more than 32 if it worked.
    if result.0 as usize > 32 {
        Ok(())
    } else {
        Err(Error::from_thread())
    }
}

/// From Windows itself: a variable of the user could name another folder.
fn windows_folder() -> Result<PathBuf> {
    let mut name = [0; 260];
    // SAFETY: the memory is ours, and Windows knows its size.
    let length = unsafe { GetWindowsDirectoryW(Some(&mut name)) } as usize;
    match name.get(..length) {
        Some(name) if length > 0 => Ok(OsString::from_wide(name).into()),
        _ => Err(Error::from_thread()),
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW};

    use super::*;

    fn bytes(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn copied(text: &str) -> Option<Copied> {
        Copied::new(text.into())
    }

    #[test]
    fn a_text_ends_at_the_zero_or_at_the_limit() {
        let all = "Bølgen\r\nis \u{1f40a}\n";
        let clean = copied("Bølgen\nis \u{1f40a}\n");
        assert_eq!(plain(&bytes(all)), clean);
        assert_eq!(plain(&bytes(&format!("{all}\0left over"))), clean);
        // An odd byte at the end is not a letter.
        assert_eq!(plain(&[&bytes(all)[..], &[7]].concat()), clean);
        assert_eq!(plain(&[]), None);
        // The ends of lines do not count twice.
        let lines = "\r\n".repeat(MAX_COPY);
        assert_eq!(plain(&bytes(&lines)), copied(&"\n".repeat(MAX_COPY)));
        assert_eq!(plain(&bytes(&(lines + "a"))), Some(Copied::TooLong));
    }

    /// What somebody else copies, and what comes back.
    #[test]
    #[ignore = "replaces what the user has copied"]
    fn the_clipboard_works_in_both_directions() {
        let soon = Duration::from_secs(3);
        let (send, heard) = mpsc::channel();
        let allowed = Arc::new(Mutex::new(true));
        let may = allowed.clone();
        let rules = Rules {
            before: false,
            allowed: Box::new(move || *may.lock().unwrap()),
        };
        let clipboard = Clipboard::start(rules, move |new| send.send(new).unwrap()).unwrap();
        // Another program, as far as the first one knows.
        let other = Listener::new().unwrap();
        let window = other.0.0 as isize;
        let now = || {
            let rules = &mut Rules {
                before: false,
                allowed: Box::new(|| true),
            };
            other.read(rules)
        };
        let long = "line ø\n".repeat(MAX_COPY / 8);
        for text in ["first", "Bølgen\nis \u{1f40a}\n", &long] {
            copy(window, text).unwrap();
            assert!(heard.recv_timeout(soon).unwrap() == copied(text));
        }
        copy(window, &"a".repeat(MAX_COPY + 1)).unwrap();
        assert_eq!(heard.recv_timeout(soon), Ok(Some(Copied::TooLong)));

        let paste = clipboard.paste();
        let send = |text: &str| match copied(text) {
            Some(Copied::Text(text)) => paste(text),
            _ => unreachable!(),
        };
        let wait_for = |text: &str| {
            let start = std::time::Instant::now();
            while now() != copied(text) {
                assert!(start.elapsed() < soon);
                // Windows tells a program that its text was replaced, and waits until it has
                // heard that.
                let mut message = MSG::default();
                // SAFETY: `message` is ours.
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) };
                thread::sleep(Duration::from_millis(5));
            }
        };
        send(&long);
        wait_for(&long);
        // It does not hear itself.
        assert!(heard.recv_timeout(Duration::from_millis(300)).is_err());

        *allowed.lock().unwrap() = false;
        send("waits");
        copy(window, "a password").unwrap();
        assert_eq!(heard.recv_timeout(soon), Ok(None));
        thread::sleep(LOOK * 2);
        assert_eq!(now(), copied("a password"));
        *allowed.lock().unwrap() = true;
        wait_for("waits");

        for name in [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("Clipboard Viewer Ignore"),
            w!("CanIncludeInClipboardHistory"),
            w!("CanUploadToCloudClipboard"),
        ] {
            open(other.0).unwrap();
            fill(&[7, 0]).unwrap();
            // SAFETY: as in `fill`: the new memory is full of zeros and belongs to Windows
            // afterwards.
            unsafe {
                let kind = RegisterClipboardFormatW(name);
                let flags = GMEM_MOVEABLE | windows::Win32::System::Memory::GMEM_ZEROINIT;
                let memory = GlobalAlloc(flags, 4).unwrap();
                SetClipboardData(kind, Some(HANDLE(memory.0))).unwrap();
                CloseClipboard().unwrap();
            }
            assert_eq!(heard.recv_timeout(soon), Ok(None));
        }
        // What was copied through it stays.
        send("stays");
        wait_for("stays");
        drop(clipboard);
        wait_for("stays");
    }

    #[test]
    fn the_desktop_is_where_windows_says() {
        assert!(windows_folder().unwrap().join("explorer.exe").is_file());
    }

    #[test]
    #[ignore = "opens the browser"]
    fn a_link_opens() {
        println!("administrator: {}", is_administrator());
        open_link("https://github.com/Woofson/flow").unwrap();
    }

    #[test]
    #[ignore = "replaces what the user has copied"]
    fn what_is_copied_can_be_pasted() {
        // SAFETY: the texts outlive the call, and the window belongs to this thread.
        let window = unsafe {
            let (style, more) = (WINDOW_STYLE(0), WINDOW_EX_STYLE(0));
            let class = w!("STATIC");
            CreateWindowExW(more, class, None, style, 0, 0, 9, 9, None, None, None, None)
        }
        .unwrap();
        for text in ["first", "Bølgen\nis \u{1f40a}\n"] {
            copy(window.0 as isize, text).unwrap();
            // SAFETY: the text ends with a zero, and nobody changes it while it is locked.
            let pasted = unsafe {
                OpenClipboard(Some(window)).unwrap();
                let memory = HGLOBAL(GetClipboardData(CF_UNICODETEXT).unwrap().0);
                let text = windows::core::PCWSTR(GlobalLock(memory).cast()).to_string();
                let _ = GlobalUnlock(memory);
                CloseClipboard().unwrap();
                text.unwrap()
            };
            assert_eq!(pasted, text.replace('\n', "\r\n"));
        }
        // SAFETY: it is ours, and nobody uses it any more.
        unsafe { DestroyWindow(window) }.unwrap();
    }
}
