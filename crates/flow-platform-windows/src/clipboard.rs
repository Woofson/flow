//! Copies text, and opens links.

use std::{
    ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, process::Command, ptr, thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{GlobalFree, HANDLE, HWND},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
            SystemInformation::GetWindowsDirectoryW,
        },
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::{Error, HSTRING, Result, w},
};

use crate::rights::is_administrator;

/// From the Windows documentation, "Standard Clipboard Formats": UTF-16 with a zero at the end.
const CF_UNICODETEXT: u32 = 13;

/// Copies this text for the window with this handle, which has to belong to this thread.
pub fn copy(window: isize, text: &str) -> Result<()> {
    let lines = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let letters: Vec<u16> = lines
        .encode_utf16()
        .filter(|c| *c != 0)
        .chain([0])
        .collect();
    let window = Some(HWND(window as _));
    let mut tries = 0;
    // SAFETY: takes no memory of ours.
    while let Err(e) = unsafe { OpenClipboard(window) } {
        // Another program may have it for a moment.
        tries += 1;
        if tries == 20 {
            return Err(e);
        }
        thread::sleep(Duration::from_millis(10));
    }
    let copied = fill(&letters);
    // SAFETY: it is open, and this thread has opened it.
    let closed = unsafe { CloseClipboard() };
    copied.and(closed)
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
    use windows::Win32::{
        Foundation::HGLOBAL,
        System::DataExchange::GetClipboardData,
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE},
    };

    use super::*;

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
