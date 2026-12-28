//! A moving test picture that covers one screen, for tests and measurements.
//!
//! It looks like the one for Linux and takes no input. Each picture shows its
//! number as 16 black or white cells, at the top and again at the bottom. A
//! recording can then be checked for torn, repeated and missing pictures.

use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Direct3D11::{ID3D11DeviceContext1, ID3D11RenderTargetView, ID3D11Texture2D},
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice1, IDXGIFactory2, IDXGISwapChain1,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::{
                GetRawInputData, HRAWINPUT, KeyboardAndMouse::VK_F24, RAWINPUT, RAWINPUTDEVICE,
                RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIM_TYPEKEYBOARD,
                RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
                PeekMessageW, RI_KEY_BREAK, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
                WM_INPUT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{Interface, w},
};

use flow_core::key_test::SPOT;

use crate::{Error, gpu::Gpu};

thread_local! {
    /// The colour of the spot. Windows calls the window's procedure on the thread that draws.
    static WHITE: Cell<bool> = const { Cell::new(false) };
}

const BACKGROUND: u32 = 0x0020_3060;
const COLOURS: [u32; 6] = [0xff4040, 0x40ff40, 0x4040ff, 0xffff40, 0xff40ff, 0xffffff];

/// Shown until this value is dropped.
pub struct TestPicture {
    stop: Arc<AtomicBool>,
    drawn: Arc<AtomicU64>,
    thread: Option<JoinHandle<Result<(), Error>>>,
}

impl TestPicture {
    /// `screen` is a name such as `\\.\DISPLAY7`. With `keys`, a spot on the picture changes
    /// between black and white each time that [`flow_core::key_test::KEY`] is pressed.
    pub fn show(screen: &str, keys: bool) -> Result<Self, Error> {
        let stop = Arc::new(AtomicBool::new(false));
        let drawn = Arc::new(AtomicU64::new(0));
        let thread = thread::Builder::new().name("test-picture".into()).spawn({
            let (screen, stop, drawn) = (screen.to_owned(), Arc::clone(&stop), Arc::clone(&drawn));
            move || {
                // Its own device, like any program whose picture is captured.
                let gpu = Gpu::of_screen(&screen)?;
                draw(&gpu, keys, &stop, &drawn)
                    .map_err(|e| Error::Graphics("draw the test picture", e))
            }
        })?;
        Ok(Self {
            stop,
            drawn,
            thread: Some(thread),
        })
    }

    /// How many pictures were sent to Windows so far.
    pub fn drawn(&self) -> u64 {
        self.drawn.load(Ordering::Relaxed)
    }

    /// Takes the picture away and reports what went wrong, if anything did.
    pub fn finish(mut self) -> Result<(), Error> {
        self.stop.store(true, Ordering::Relaxed);
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            _ => Err(Error::Ended),
        }
    }
}

impl Drop for TestPicture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A borderless window that is above all others and never gets the focus.
struct Window(HWND);

impl Window {
    fn new(area: RECT) -> windows::core::Result<Self> {
        // SAFETY: the class name is a constant, and the class outlives the window
        // because it is never unregistered. Registering it twice does nothing.
        unsafe {
            // Sizes are in real pixels, whatever scaling the desktop uses.
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(None)?.into();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_procedure),
                hInstance: instance,
                lpszClassName: w!("flow-test-picture"),
                ..Default::default()
            });
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("flow-test-picture"),
                w!("Remote Host test picture"),
                WS_POPUP,
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                None,
                None,
                Some(instance),
                None,
            )?;
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            Ok(Self(window))
        }
    }

    /// Asks for all key presses, whichever window is in front.
    fn listen(&self) -> windows::core::Result<()> {
        let keyboard = RAWINPUTDEVICE {
            // Generic desktop controls, and there the keyboard, from the USB HID usage tables.
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: self.0,
        };
        // SAFETY: the size is the one of the structure, and the window is ours.
        unsafe { RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32) }
    }

    /// Answers Windows, which otherwise treats the window as hanging.
    fn answer(&self) {
        let mut message = MSG::default();
        // SAFETY: the message is valid for writing, and used only after that.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this thread and is not used after this.
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// Whether this message says that the key for measuring went down.
fn is_press(about: LPARAM) -> bool {
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `input` has room for `size` bytes, and only the part for keyboards is read,
    // once Windows has said that it is one.
    unsafe {
        let read = GetRawInputData(
            HRAWINPUT(about.0 as _),
            RID_INPUT,
            Some((&raw mut input).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        );
        if read == u32::MAX || input.header.dwType != RIM_TYPEKEYBOARD.0 {
            return false;
        }
        let key = input.data.keyboard;
        key.VKey == VK_F24.0 && u32::from(key.Flags) & RI_KEY_BREAK == 0
    }
}

extern "system" fn window_procedure(w: HWND, message: u32, a: WPARAM, b: LPARAM) -> LRESULT {
    if message == WM_INPUT && is_press(b) {
        WHITE.set(!WHITE.get());
    }
    // SAFETY: passes on what Windows gave us.
    unsafe { DefWindowProcW(w, message, a, b) }
}

fn draw(gpu: &Gpu, keys: bool, stop: &AtomicBool, drawn: &AtomicU64) -> windows::core::Result<()> {
    let area = gpu.area();
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    let window = Window::new(area)?;
    if keys {
        window.listen()?;
    }
    let description = DXGI_SWAP_CHAIN_DESC1 {
        Width: width as u32,
        Height: height as u32,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ..Default::default()
    };
    let context: ID3D11DeviceContext1 = gpu.context().cast()?;
    let mut view: Option<ID3D11RenderTargetView> = None;
    // SAFETY: window and device outlive the swap chain, and the pointers are valid.
    let (chain, view): (IDXGISwapChain1, _) = unsafe {
        // At most one picture waits to be shown.
        gpu.device()
            .cast::<IDXGIDevice1>()?
            .SetMaximumFrameLatency(1)?;
        let factory: IDXGIFactory2 = gpu.adapter().GetParent()?;
        let chain =
            factory.CreateSwapChainForHwnd(gpu.device(), window.0, &description, None, None)?;
        // With this swap effect, buffer 0 is always the one to draw to.
        let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
        gpu.device()
            .CreateRenderTargetView(&buffer, None, Some(&mut view))?;
        (chain, view.ok_or_else(windows::core::Error::empty)?)
    };

    // Positions are for 1920x1080 and scaled to the real size.
    let (sx, sy) = (|v: i32| v * width / 1920, |v: i32| v * height / 1080);
    let fill = |colour: u32, x: i32, y: i32, w: i32, h: i32| {
        let area = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        // SAFETY: the view belongs to this device.
        unsafe { context.ClearView(&view, &rgba(colour), Some(&[area])) };
    };
    let mut number = 0u64;
    while !stop.load(Ordering::Relaxed) {
        window.answer();
        fill(BACKGROUND, 0, 0, width, height);
        for (i, colour) in (0..).zip(COLOURS) {
            let room = (width - sx(200)) as u64;
            let x = (number * sx(6 + i * 3) as u64 % room) as i32;
            fill(colour, x, sy(150 + i * 130), sx(200), sy(110));
        }
        for bit in 0..16 {
            let colour = if number >> bit & 1 == 1 { 0xffffff } else { 0 };
            for y in [20, 980] {
                let (left, right) = (sx(bit * 100), sx(bit * 100 + 100));
                fill(colour, left, sy(y), right - left, sy(80));
            }
        }
        if keys {
            let [left, top, wide, high] = SPOT.map(|v| v as i32);
            let colour = if WHITE.get() { 0xffffff } else { 0 };
            fill(colour, sx(left), sy(top), sx(wide), sy(high));
        }
        // Waits for the screen's next refresh.
        // SAFETY: takes no pointers.
        unsafe { chain.Present(1, DXGI_PRESENT(0)) }.ok()?;
        number += 1;
        drawn.store(number, Ordering::Relaxed);
    }
    Ok(())
}

fn rgba(colour: u32) -> [f32; 4] {
    let part = |shift: u32| (colour >> shift & 0xff) as f32 / 255.0;
    [part(16), part(8), part(0), 1.0]
}
