//! What the mouse pointer looks like on one output.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::FileExt},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_proto::control::{MAX_POINTER, Pointer};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_output::{self, WlOutput},
        wl_pointer::WlPointer,
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
    },
};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_cursor_session_v1::{self, ExtImageCopyCaptureCursorSessionV1},
        ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
        ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
        ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
    },
};

use crate::{
    capture::Error,
    hyprland::Hyprland,
    wayland::{self, Stop, wayland},
};

/// Larger pointers are not copied at all.
const MAX_SIDE: u32 = 1024;
const SETUP: Duration = Duration::from_secs(3);
/// After a copy that did not work, such as when the size has just changed.
const RETRY: Duration = Duration::from_millis(10);

/// Follows the pointer in a thread of its own. Dropping it stops that.
pub struct PointerWatch {
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl PointerWatch {
    /// Calls `show` for every new look, and with `None` if there is no picture of it.
    /// Hyprland 0.57 always gives an empty one, also for a pointer that can be seen.
    /// If the desktop cannot tell, `failed` gets the reason.
    pub fn start(
        hyprland: &Hyprland,
        output: &str,
        mut show: impl FnMut(Option<Pointer>) + Send + 'static,
        failed: impl FnOnce(Error) + Send + 'static,
    ) -> Result<Self, Error> {
        let connection = wayland::connect(hyprland)?;
        let stop = Stop::new().map_err(Error::Io)?;
        let output = output.to_owned();
        let thread = thread::Builder::new().name("pointer".into()).spawn({
            let stop = stop.clone();
            move || {
                if let Err(e) = watch(&connection, &output, &stop, &mut show) {
                    failed(e);
                }
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread.map_err(Error::Io)?),
        })
    }
}

impl Drop for PointerWatch {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
struct State {
    outputs: Vec<(u32, String)>,
    has_mouse: bool,
    /// The pointer is on this output.
    inside: bool,
    hot: (i32, i32),
    size: (u32, u32),
    formats: Vec<wl_shm::Format>,
    described: bool,
    ended: bool,
    copied: Option<bool>,
}

fn watch(
    connection: &Connection,
    output: &str,
    stop: &Stop,
    show: &mut impl FnMut(Option<Pointer>),
) -> Result<(), Error> {
    let (globals, mut queue) = registry_queue_init::<State>(connection).map_err(wayland)?;
    let handle = queue.handle();
    let mut state = State::default();
    let outputs: Vec<(u32, WlOutput)> = globals
        .contents()
        .clone_list()
        .into_iter()
        .filter(|g| g.interface == "wl_output" && g.version >= 4)
        .map(|g| (g.name, globals.registry().bind(g.name, 4, &handle, g.name)))
        .collect();
    let seat: WlSeat = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
    queue.roundtrip(&mut state).map_err(wayland)?;
    let id = state.outputs.iter().find(|o| o.1 == output).map(|o| o.0);
    let wl_output = outputs.iter().find(|o| Some(o.0) == id).map(|o| &o.1);
    let wl_output = wl_output.ok_or_else(|| Error::NoOutput(output.to_owned()))?;
    // Asking a desktop without any mouse for one is an error. Our own virtual one counts.
    let deadline = Some(Instant::now() + SETUP);
    if !wayland::wait(connection, &mut queue, &mut state, stop, deadline, |s| {
        s.has_mouse
    })? {
        return Ok(());
    }
    let mouse = seat.get_pointer(&handle, ());
    let shm: WlShm = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
    let sources: ExtOutputImageCaptureSourceManagerV1 =
        globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
    let captures: ExtImageCopyCaptureManagerV1 =
        globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
    let source = sources.create_source(wl_output, &handle, ());

    while !stop.is_stopped() {
        state = State::default();
        let cursor = captures.create_pointer_cursor_session(&source, &mouse, &handle, ());
        // Until the pointer is here, copies of it are only black.
        let is_here = wayland::wait(connection, &mut queue, &mut state, stop, None, |s| s.inside)?;
        if !is_here {
            cursor.destroy();
            break;
        }
        let session = cursor.get_capture_session(&handle, ());
        let result = follow(
            connection, &mut queue, &mut state, stop, &session, &shm, show,
        );
        session.destroy();
        cursor.destroy();
        result?;
        // Hyprland ends the session when it has no pointer to show.
        let pause = Some(Instant::now() + RETRY);
        wayland::wait(connection, &mut queue, &mut state, stop, pause, |_| false)?;
    }
    source.destroy();
    let _ = connection.flush();
    Ok(())
}

/// Copies every new look while the pointer stays on the output.
fn follow(
    connection: &Connection,
    queue: &mut wayland_client::EventQueue<State>,
    state: &mut State,
    stop: &Stop,
    session: &ExtImageCopyCaptureSessionV1,
    shm: &WlShm,
    show: &mut impl FnMut(Option<Pointer>),
) -> Result<(), Error> {
    let handle = queue.handle();
    loop {
        let known = |s: &State| s.described || s.ended || !s.inside;
        if !wayland::wait(connection, queue, state, stop, None, known)?
            || state.ended
            || !state.inside
        {
            return Ok(());
        }
        let (width, height) = state.size;
        let Some(format) = state.formats.iter().copied().find(|f| bytes(*f).is_some()) else {
            return Err(Error::Wayland("no usable format for the pointer".into()));
        };
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            // Wait for another one.
            state.described = false;
            continue;
        }
        let stride = width * 4;
        let len = stride * height;
        let memory = rustix::fs::memfd_create("flow-pointer", rustix::fs::MemfdFlags::CLOEXEC);
        let memory = File::from(memory.map_err(|e| Error::Io(e.into()))?);
        memory.set_len(len.into()).map_err(Error::Io)?;
        let pool = shm.create_pool(memory.as_fd(), len as i32, &handle, ());
        let (w, h) = (width as i32, height as i32);
        let buffer = pool.create_buffer(0, w, h, stride as i32, format, &handle, ());
        pool.destroy();

        let size = state.size;
        let mut pixels = vec![0; len as usize];
        let mut last = None;
        while state.size == size {
            state.copied = None;
            let frame = session.create_frame(&handle, ());
            frame.attach_buffer(&buffer);
            frame.damage_buffer(0, 0, w, h);
            frame.capture();
            // The next answer comes when the look changes.
            loop {
                let hot = state.hot;
                let news = |s: &State| s.copied.is_some() || s.ended || !s.inside || s.hot != hot;
                let goes_on = wayland::wait(connection, queue, state, stop, None, news)?;
                if !goes_on || state.ended || !state.inside {
                    frame.destroy();
                    buffer.destroy();
                    return Ok(());
                }
                if state.copied == Some(true) {
                    memory.read_exact_at(&mut pixels, 0).map_err(Error::Io)?;
                    last = Some(rgba(&pixels, format));
                }
                // The point that clicks is told apart from the picture, often later.
                if let Some(picture) = &last {
                    show(pointer(picture, size, state.hot));
                }
                if state.copied.is_some() {
                    break;
                }
            }
            frame.destroy();
            if state.copied == Some(false) {
                let pause = Some(Instant::now() + RETRY);
                wayland::wait(connection, queue, state, stop, pause, |_| false)?;
            }
        }
        buffer.destroy();
    }
}

/// Where red, green, blue and opacity are in the four bytes of a pixel.
fn bytes(format: wl_shm::Format) -> Option<[usize; 4]> {
    match format {
        wl_shm::Format::Argb8888 => Some([2, 1, 0, 3]),
        wl_shm::Format::Abgr8888 => Some([0, 1, 2, 3]),
        _ => None,
    }
}

/// Wayland multiplies the colours with the opacity, and we do not.
fn rgba(pixels: &[u8], format: wl_shm::Format) -> Vec<u8> {
    let order = bytes(format).unwrap_or([0, 1, 2, 3]);
    let (pixels, _) = pixels.as_chunks::<4>();
    let convert = |pixel: &[u8; 4]| {
        let [r, g, b, a] = order.map(|at| pixel[at]);
        let whole = |v: u8| match a {
            0 => 0,
            a => (u32::from(v) * 255 / u32::from(a)).min(255) as u8,
        };
        [whole(r), whole(g), whole(b), a]
    };
    pixels.iter().flat_map(convert).collect()
}

/// `None` if nothing of it can be seen. A very large one is made smaller.
fn pointer(rgba: &[u8], (width, height): (u32, u32), hot: (i32, i32)) -> Option<Pointer> {
    let (pixels, _) = rgba.as_chunks::<4>();
    if pixels.iter().all(|pixel| pixel[3] == 0) {
        return None;
    }
    let step = width.max(height).div_ceil(MAX_POINTER.into()).max(1);
    let (w, h) = (width.div_ceil(step), height.div_ceil(step));
    let row = |y: u32| (0..w).map(move |x| (y * step * width + x * step) as usize);
    let all = (0..h).flat_map(row);
    let inside = |v: i32, side: u32| (v.max(0) as u32 / step).min(side - 1) as u16;
    Some(Pointer {
        width: w as u16,
        height: h as u16,
        hot: (inside(hot.0, w), inside(hot.1, h)),
        pixels: all.flat_map(|at| pixels[at]).collect(),
    })
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.outputs.push((*id, name));
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(has),
        } = event
        {
            state.has_mouse = has.contains(wl_seat::Capability::Pointer);
        }
    }
}

impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureCursorSessionV1,
        event: ext_image_copy_capture_cursor_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_cursor_session_v1::Event;
        match event {
            Event::Enter => state.inside = true,
            Event::Leave => state.inside = false,
            Event::Hotspot { x, y } => state.hot = (x, y),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::Stopped => state.ended = true,
            Event::Done => state.described = true,
            Event::BufferSize { width, height } => state.size = (width, height),
            Event::ShmFormat {
                format: WEnum::Value(format),
            } if !state.formats.contains(&format) => state.formats.push(format),
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => state.copied = Some(true),
            Event::Failed { .. } => state.copied = Some(false),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlPointer);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_put_in_order_and_made_whole() {
        // Half see-through orange, and nothing.
        let pixels = [0, 64, 128, 128, 9, 9, 9, 0];
        let seen = rgba(&pixels, wl_shm::Format::Argb8888);
        assert_eq!(seen, [255, 127, 0, 128, 0, 0, 0, 0]);
    }

    #[test]
    fn an_empty_picture_is_none() {
        assert_eq!(pointer(&[0; 16], (2, 2), (0, 0)), None);
    }

    #[test]
    fn large_pointers_become_smaller_and_stay_valid() {
        for size in [(24, 24), (127, 127), (128, 128), (300, 7), (1024, 1024)] {
            let pixels = vec![200; (size.0 * size.1 * 4) as usize];
            for hot in [(0, 0), (-5, 3), (5000, 5000)] {
                let pointer = pointer(&pixels, size, hot).unwrap();
                let message = flow_proto::control::Message::Pointer(Some(pointer));
                assert!(message.to_bytes().is_ok(), "{size:?} {hot:?}");
            }
        }
    }
}
