//! Tells what the mouse pointer looks like, and whether a program holds it.

use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use flow_proto::control::Pointer;
use windows::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    },
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        WindowsAndMessaging::{
            CURSORINFO, GetClipCursor, GetCursorInfo, GetIconInfo, GetSystemMetrics, HCURSOR,
            HICON, ICONINFO, SM_MOUSEPRESENT,
        },
    },
};

use crate::{
    Error,
    controls::LastMove,
    desktop,
    gpu::Gpu,
    hold::{Hold, Seen},
    icon::blend,
    system::now,
};

/// Looking costs a few microseconds.
const LOOK: Duration = Duration::from_millis(8);
/// A program can change the picture of a pointer without Windows telling, so it is read
/// again after this time.
const AGAIN: Duration = Duration::from_millis(500);
/// The largest pointer that is read, far above what Windows offers.
const MAX_SIDE: i32 = 1024;

/// Watches the pointer until it is dropped.
pub struct PointerWatch {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PointerWatch {
    /// `look` gets every new look of the pointer. `hold` hears again and again whether a
    /// program holds the mouse.
    pub fn start(
        gpu: &Gpu,
        last_move: LastMove,
        look: impl Fn(Option<Pointer>) + Send + 'static,
        hold: impl Fn(bool) + Send + 'static,
    ) -> Result<Self, Error> {
        let stop = Arc::new(AtomicBool::new(false));
        let screen = gpu.area();
        let thread = thread::Builder::new().name("pointer".into()).spawn({
            let stop = Arc::clone(&stop);
            move || watch(screen, &last_move, &stop, &look, &hold)
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for PointerWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn watch(
    screen: RECT,
    last_move: &LastMove,
    stop: &AtomicBool,
    look: &dyn Fn(Option<Pointer>),
    hold: &dyn Fn(bool),
) {
    desktop::follow();
    // SAFETY: changes only this thread. Places are then in real pixels.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: takes no pointers. Without a mouse, Windows can hide the pointer all the time.
    let has_mouse = || unsafe { GetSystemMetrics(SM_MOUSEPRESENT) } != 0;
    let mut holding = Hold::default();
    // The pointer that was read last, when, and whether nothing of it can be seen.
    let mut last: Option<(HCURSOR, Duration, bool)> = None;
    while !stop.load(Ordering::Relaxed) {
        let mut about = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // It fails while the computer is locked, and nothing changes then.
        // SAFETY: the structure knows its size and is valid for writing.
        if unsafe { GetCursorInfo(&mut about) }.is_ok() {
            let (now, cursor) = (now(), about.hCursor);
            // While it is hidden, the client keeps the look from before.
            if !cursor.is_invalid()
                && last.is_none_or(|(old, at, _)| old != cursor || now - at >= AGAIN)
                // The program can take it away meanwhile. Then there is a next one.
                && let Some(picture) = read(cursor)
            {
                last = Some((cursor, now, picture.is_none()));
                if picture.is_some() {
                    look(picture);
                }
            }
            // Some games use an empty picture instead of hiding it.
            let empty = last.is_some_and(|(old, _, empty)| empty && old == cursor);
            let hidden = about.flags.0 == 0 || empty;
            let confined = hidden && is_confined(screen);
            let seen = Seen {
                hidden: hidden && (confined || empty || has_mouse()),
                confined,
                moved: last_move.get(),
            };
            hold(holding.look(seen, now));
        }
        thread::sleep(LOOK);
    }
}

/// Whether the pointer has to stay in a part of the screen.
fn is_confined(screen: RECT) -> bool {
    let mut part = RECT::default();
    // SAFETY: valid for writing.
    let known = unsafe { GetClipCursor(&mut part) }.is_ok();
    known
        && (part.left > screen.left
            || part.top > screen.top
            || part.right < screen.right
            || part.bottom < screen.bottom)
}

/// A picture that Windows gave us to keep.
struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: it is ours and not used after this. An empty one is refused.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

/// `None` if it cannot be read, and `Some(None)` if nothing of it can be seen.
fn read(cursor: HCURSOR) -> Option<Option<Pointer>> {
    let mut icon = ICONINFO::default();
    // SAFETY: valid for writing. A cursor that is gone gives an error.
    unsafe { GetIconInfo(HICON(cursor.0), &mut icon) }.ok()?;
    let (mask, colour) = (Bitmap(icon.hbmMask), Bitmap(icon.hbmColor));
    let (width, height, mask) = pixels(&mask)?;
    let hot = (icon.xHotspot as i32, icon.yHotspot as i32);
    // Pointers without colours have two pictures in the mask, one above the other.
    let (height, mask, colour) = if colour.0.is_invalid() {
        let half = height / 2;
        let (upper, lower) = mask.split_at(width * half * 4);
        (half, upper.to_vec(), lower.to_vec())
    } else {
        let (w, h, colour) = pixels(&colour)?;
        if (w, h) != (width, height) {
            return None;
        }
        (height, mask, colour)
    };
    let size = (width as u32, height as u32);
    Some(Pointer::shrunk(&blend(&mask, &colour, width), size, hot))
}

/// Width, height, and blue, green, red and opacity of every pixel, row by row from the top.
fn pixels(bitmap: &Bitmap) -> Option<(usize, usize, Vec<u8>)> {
    let mut about = BITMAP::default();
    let size = size_of::<BITMAP>() as i32;
    let to: *mut c_void = (&raw mut about).cast();
    // SAFETY: `about` has room for `size` bytes.
    if unsafe { GetObjectW(bitmap.0.into(), size, Some(to)) } != size {
        return None;
    }
    let (width, height) = (about.bmWidth, about.bmHeight);
    // Without colours, there are two of them in the height.
    if !(1..=MAX_SIDE).contains(&width) || !(1..=2 * MAX_SIDE).contains(&height) {
        return None;
    }
    let mut wanted = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative means that the first row is the upper one.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let (columns, rows) = (width as usize, height as usize);
    let mut pixels = vec![0u8; columns * rows * 4];
    let to: *mut c_void = pixels.as_mut_ptr().cast();
    // SAFETY: `pixels` has room for all rows with four bytes per pixel, as `wanted` says,
    // and the device context is given back.
    let copied = unsafe {
        let screen = GetDC(None);
        let copied = GetDIBits(
            screen,
            bitmap.0,
            0,
            height as u32,
            Some(to),
            &mut wanted,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, screen);
        copied
    };
    (copied == height).then_some((columns, rows, pixels))
}
