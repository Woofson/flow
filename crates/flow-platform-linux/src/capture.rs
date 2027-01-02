//! Captures an output into GPU buffers with `ext_image_copy_capture_v1`.
//!
//! A thread keeps one capture request open at all times and hands each frame
//! over through [`Latest`]. Pixels are never read or copied by the CPU: buffers
//! come from GBM, and only their DMA-BUF descriptors leave this module.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_core::{
    capture::{Capture, CapturedFrame, FrameInfo},
    latest::{Latest, Taken},
};
use gbm::{BufferObject, BufferObjectFlags, Device, Format, Modifier};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols::{
    ext::{
        image_capture_source::v1::client::{
            ext_image_capture_source_v1::ExtImageCaptureSourceV1,
            ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        },
        image_copy_capture::v1::client::{
            ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
            ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
            ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
        },
    },
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
    },
};

use crate::{
    hyprland::{self, Hyprland},
    now,
    wayland::{self, Stop, wayland},
};

/// One buffer being filled, one waiting, one in use by the caller, one spare.
const BUFFERS: usize = 4;
const SETUP_TIMEOUT: Duration = Duration::from_secs(3);
/// Give up after this many failed captures in a row.
const MAX_FAILURES: u32 = 10;
/// `DRM_FORMAT_MOD_INVALID`: a layout that only the driver knows.
const MODIFIER_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Debug)]
pub enum Error {
    Hyprland(hyprland::Error),
    Io(io::Error),
    Wayland(String),
    /// The output does not exist.
    NoOutput(String),
    /// Hyprland and the graphics driver share no usable buffer layout.
    NoGpuBuffers(String),
    /// The output was removed or Hyprland ended the capture.
    Ended,
    /// The output changed its size or format.
    Changed,
    Failing,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hyprland(e) => e.fmt(f),
            Self::Io(e) => write!(f, "capture: {e}"),
            Self::Wayland(e) => write!(f, "Wayland: {e}"),
            Self::NoOutput(name) => write!(f, "there is no output {name}"),
            Self::NoGpuBuffers(why) => write!(f, "cannot capture into GPU memory: {why}"),
            Self::Ended => f.write_str("the captured output is gone"),
            Self::Changed => f.write_str("the captured output changed its size or format"),
            Self::Failing => f.write_str("Hyprland keeps failing to capture the output"),
        }
    }
}

impl std::error::Error for Error {}

impl From<hyprland::Error> for Error {
    fn from(e: hyprland::Error) -> Self {
        Self::Hyprland(e)
    }
}

/// A single-plane GPU buffer that other graphics APIs can import.
#[derive(Debug)]
pub struct DmaBuf {
    pub fd: OwnedFd,
    /// Tells the buffers of one capture apart, so an import can be reused.
    pub index: usize,
    pub width: u32,
    pub height: u32,
    /// DRM format code.
    pub fourcc: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
}

/// A captured frame. All times are on the clock of [`crate::now`].
#[derive(Debug)]
pub struct Frame {
    pub buffer: Arc<DmaBuf>,
    /// Counts captured frames, dropped ones included.
    pub number: u64,
    /// When we asked for it.
    pub requested: Duration,
    /// When Hyprland says it was shown.
    pub presented: Option<Duration>,
    /// When we were told that the buffer is complete.
    pub ready: Duration,
    free: Sender<usize>,
}

impl CapturedFrame for Frame {
    type Image = Arc<DmaBuf>;

    fn image(&self) -> &Arc<DmaBuf> {
        &self.buffer
    }

    fn info(&self) -> FrameInfo {
        FrameInfo {
            number: self.number,
            presented: self.presented,
            ready: self.ready,
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // Fails only when the capture has ended, and then nobody needs it.
        let _ = self.free.send(self.buffer.index);
    }
}

/// A running capture. Dropping it stops the thread.
pub struct ScreenCapture {
    frames: Arc<Latest<Frame>>,
    stop: Stop,
    thread: Option<JoinHandle<Result<(), Error>>>,
}

impl ScreenCapture {
    /// Starts capturing an output, and returns once its buffers are ready.
    pub fn start(hyprland: &Hyprland, output: &str) -> Result<Self, Error> {
        let connection = wayland::connect(hyprland)?;
        let stop = Stop::new().map_err(Error::Io)?;
        let frames = Arc::new(Latest::default());
        let (ready, is_ready) = mpsc::channel();
        let thread = thread::Builder::new().name("capture".into()).spawn({
            let (stop, frames, output) = (stop.clone(), Arc::clone(&frames), output.to_owned());
            move || {
                // Closes the slot even if this thread panics.
                let _close = CloseOnDrop(&frames);
                let mut worker = Worker::new(connection, &output, stop)?;
                let _ = ready.send(());
                worker.run(&frames)
            }
        });
        let mut capture = Self {
            frames,
            stop,
            thread: Some(thread.map_err(Error::Io)?),
        };
        match is_ready.recv() {
            Ok(()) => Ok(capture),
            Err(_) => Err(capture.end_reason()),
        }
    }

    fn end_reason(&mut self) -> Error {
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(Err(e))) => e,
            _ => Error::Ended,
        }
    }
}

impl Capture for ScreenCapture {
    type Frame = Frame;
    type Error = Error;

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Frame>, Error> {
        match self.frames.take(timeout) {
            Taken::Item(frame) => Ok(Some(frame)),
            Taken::Empty => Ok(None),
            Taken::Closed => Err(self.end_reason()),
        }
    }

    fn dropped(&self) -> u64 {
        self.frames.replaced()
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct CloseOnDrop<'a>(&'a Latest<Frame>);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// What Hyprland told us so far.
#[derive(Default)]
struct State {
    outputs: Vec<(u32, String)>,
    size: (u32, u32),
    device: Option<u64>,
    formats: Vec<(u32, Vec<u64>)>,
    /// A complete set of the values above has arrived.
    described: bool,
    /// A new description has started after the first one.
    changed: bool,
    ended: bool,
    import_failed: bool,
    presented: Option<Duration>,
    result: Option<Result<(), FailureReason>>,
}

struct Buffer {
    wl: WlBuffer,
    shared: Arc<DmaBuf>,
    // Keeps the memory allocated.
    _memory: BufferObject<()>,
}

struct Worker {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    stop: Stop,
    session: ExtImageCopyCaptureSessionV1,
    source: ExtImageCaptureSourceV1,
    buffers: Vec<Buffer>,
}

impl Worker {
    fn new(connection: Connection, output: &str, stop: Stop) -> Result<Self, Error> {
        let (globals, mut queue) = registry_queue_init::<State>(&connection).map_err(wayland)?;
        let handle = queue.handle();
        let mut state = State::default();

        let outputs: Vec<(u32, WlOutput)> = globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output" && g.version >= 4)
            .map(|g| (g.name, globals.registry().bind(g.name, 4, &handle, g.name)))
            .collect();
        queue.roundtrip(&mut state).map_err(wayland)?;
        let id = state.outputs.iter().find(|o| o.1 == output).map(|o| o.0);
        let wl_output = outputs
            .iter()
            .find(|o| Some(o.0) == id)
            .map(|o| &o.1)
            .ok_or_else(|| Error::NoOutput(output.to_owned()))?;

        let sources: ExtOutputImageCaptureSourceManagerV1 =
            globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
        let captures: ExtImageCopyCaptureManagerV1 =
            globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
        let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&handle, 3..=3, ()).map_err(wayland)?;

        let source = sources.create_source(wl_output, &handle, ());
        let session = captures.create_session(&source, Options::empty(), &handle, ());
        let deadline = Some(Instant::now() + SETUP_TIMEOUT);
        let described = wayland::wait(&connection, &mut queue, &mut state, &stop, deadline, |s| {
            s.described || s.ended
        })?;
        if !described || state.ended {
            return Err(Error::Ended);
        }

        let buffers = allocate(&state, &dmabuf, &handle)?;
        // Hyprland answers with an error here if it cannot use the buffers.
        queue.roundtrip(&mut state).map_err(wayland)?;
        if state.import_failed {
            return Err(Error::NoGpuBuffers("Hyprland refused the buffers".into()));
        }
        Ok(Self {
            connection,
            queue,
            state,
            stop,
            session,
            source,
            buffers,
        })
    }

    fn run(&mut self, frames: &Latest<Frame>) -> Result<(), Error> {
        let (free, freed) = mpsc::channel();
        for index in 0..self.buffers.len() {
            let _ = free.send(index);
        }
        let mut number = 0;
        let mut failures = 0;
        while let Some(index) = self.free_buffer(&freed) {
            let requested = now();
            match self.capture(index)? {
                None => break,
                Some(Ok(())) => {
                    failures = 0;
                    frames.put(Frame {
                        buffer: Arc::clone(&self.buffers[index].shared),
                        number,
                        requested,
                        presented: self.state.presented,
                        ready: now(),
                        free: free.clone(),
                    });
                    number += 1;
                }
                Some(Err(FailureReason::BufferConstraints)) => return Err(Error::Changed),
                Some(Err(FailureReason::Stopped)) => return Err(Error::Ended),
                Some(Err(_)) => {
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        return Err(Error::Failing);
                    }
                    let _ = free.send(index);
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        Ok(())
    }

    /// Waits for an unused buffer. Returns `None` when the capture is stopped.
    fn free_buffer(&self, freed: &Receiver<usize>) -> Option<usize> {
        loop {
            if self.stop.is_stopped() {
                return None;
            }
            match freed.recv_timeout(Duration::from_millis(20)) {
                Ok(index) => return Some(index),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Captures the next change of the output. Returns `None` when stopped.
    fn capture(&mut self, index: usize) -> Result<Option<Result<(), FailureReason>>, Error> {
        let buffer = &self.buffers[index];
        let (width, height) = (buffer.shared.width as i32, buffer.shared.height as i32);
        self.state.presented = None;
        self.state.result = None;
        let frame = self.session.create_frame(&self.queue.handle(), ());
        frame.attach_buffer(&buffer.wl);
        // The buffer holds an older frame, so all of it has to be written.
        frame.damage_buffer(0, 0, width, height);
        frame.capture();
        let finished = wayland::wait(
            &self.connection,
            &mut self.queue,
            &mut self.state,
            &self.stop,
            None,
            |s| s.result.is_some() || s.ended || s.changed,
        );
        frame.destroy();
        if !finished? {
            return Ok(None);
        }
        if self.state.ended {
            return Err(Error::Ended);
        }
        if self.state.changed {
            return Err(Error::Changed);
        }
        Ok(self.state.result)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.session.destroy();
        self.source.destroy();
        for buffer in &self.buffers {
            buffer.wl.destroy();
        }
        let _ = self.connection.flush();
    }
}

/// In a picture that is stored row by row, every row takes a multiple of this, in bytes.
const ROW: u32 = 256;

fn allocate(
    state: &State,
    dmabuf: &ZwpLinuxDmabufV1,
    handle: &QueueHandle<State>,
) -> Result<Vec<Buffer>, Error> {
    let none = |why: &str| Error::NoGpuBuffers(why.to_owned());
    let (width, height) = state.size;
    let (Ok(w), Ok(h)) = (i32::try_from(width), i32::try_from(height)) else {
        return Err(none("bad size"));
    };
    let format = Format::Xrgb8888;
    let fourcc = format as u32;
    let modifiers: Vec<Modifier> = state
        .formats
        .iter()
        .filter(|f| f.0 == fourcc)
        .flat_map(|f| &f.1)
        .filter(|m| **m != MODIFIER_INVALID)
        .map(|m| Modifier::from(*m))
        .collect();
    if modifiers.is_empty() {
        return Err(none("Hyprland offers no known layout for XRGB8888"));
    }
    let id = state.device.ok_or_else(|| none("no graphics card named"))?;
    let device = Device::new(open_render_node(id)?).map_err(Error::Io)?;
    // AMD cards also have layouts with extra parts for compression. Encoders do not take them.
    let modifiers: Vec<Modifier> = modifiers
        .into_iter()
        .filter(|m| device.format_modifier_plane_count(format, *m) == Some(1))
        .filter(|m| !compressed_by_intel((*m).into()))
        .collect();
    if modifiers.is_empty() {
        return Err(none("every layout for XRGB8888 is compressed"));
    }

    (0..BUFFERS)
        .map(|index| {
            let (shared, memory) = DmaBuf::allocate(&device, state.size, &modifiers, index)?;
            let params = dmabuf.create_params(handle, ());
            params.add(
                shared.fd.as_fd(),
                0,
                shared.offset,
                shared.stride,
                (shared.modifier >> 32) as u32,
                shared.modifier as u32,
            );
            let flags = zwp_linux_buffer_params_v1::Flags::empty();
            let wl = params.create_immed(w, h, fourcc, flags, handle, ());
            params.destroy();
            Ok(Buffer {
                wl,
                shared: Arc::new(shared),
                _memory: memory,
            })
        })
        .collect()
}

/// Newer Intel cards keep what belongs to the compression elsewhere, so that these layouts
/// look like one part too. Their encoder takes only the plain ones: X, Y and 4.
fn compressed_by_intel(modifier: u64) -> bool {
    const INTEL: u64 = 1;
    modifier >> 56 == INTEL && !matches!(modifier & 0x00ff_ffff_ffff_ffff, 1 | 2 | 9)
}

#[test]
fn only_compressed_layouts_of_intel_are_left_out() {
    let intel = |n: u64| 1 << 56 | n;
    assert!([1, 2, 9].iter().all(|n| !compressed_by_intel(intel(*n))));
    assert!(
        [4, 6, 10, 11, 12, 13, 17]
            .iter()
            .all(|n| compressed_by_intel(intel(*n)))
    );
    // Row by row, and a layout of AMD.
    assert!(!compressed_by_intel(0) && !compressed_by_intel(2 << 56 | 0x1801));
}

impl DmaBuf {
    /// Makes one in the memory of `device`, for XRGB8888 and in one of the layouts.
    pub fn allocate(
        device: &Device<File>,
        (width, height): (u32, u32),
        layouts: &[Modifier],
        index: usize,
    ) -> Result<(Self, BufferObject<()>), Error> {
        let format = Format::Xrgb8888;
        let make = |width: u32, layouts: &[Modifier]| {
            let (layouts, usage) = (layouts.iter().copied(), BufferObjectFlags::RENDERING);
            device
                .create_buffer_object_with_modifiers2::<()>(width, height, format, layouts, usage)
                .map_err(Error::Io)
        };
        let mut memory = make(width, layouts)?;
        // Intel cards make rows of any length here, and their encoder reads some of them
        // wrongly. The others already round up.
        if memory.modifier() == Modifier::Linear && memory.stride_for_plane(0) % ROW != 0 {
            memory = make(width.next_multiple_of(ROW / 4), &[Modifier::Linear])?;
        }
        if memory.plane_count() != 1 {
            let why = "the driver split the buffer into several planes";
            return Err(Error::NoGpuBuffers(why.to_owned()));
        }
        let shared = Self {
            fd: memory
                .fd_for_plane(0)
                .map_err(|e| Error::NoGpuBuffers(e.to_string()))?,
            index,
            width,
            height,
            fourcc: format as u32,
            modifier: memory.modifier().into(),
            stride: memory.stride_for_plane(0),
            offset: memory.offset(0),
        };
        Ok((shared, memory))
    }
}

/// Opens the graphics card Hyprland renders on.
fn open_render_node(id: u64) -> Result<File, Error> {
    for entry in fs::read_dir("/dev/dri").map_err(Error::Io)? {
        let path = entry.map_err(Error::Io)?.path();
        if fs::metadata(&path).is_ok_and(|m| m.rdev() == id) {
            let mut options = OpenOptions::new();
            return options.read(true).write(true).open(path).map_err(Error::Io);
        }
    }
    Err(Error::NoGpuBuffers("graphics card not found".into()))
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
            _ if state.described => state.changed = true,
            Event::BufferSize { width, height } => state.size = (width, height),
            Event::DmabufDevice { device } => {
                state.device = device.as_slice().try_into().ok().map(u64::from_ne_bytes);
            }
            Event::DmabufFormat { format, modifiers } => {
                let (list, _) = modifiers.as_chunks::<8>();
                let list = list.iter().map(|m| u64::from_ne_bytes(*m)).collect();
                state.formats.push((format, list));
            }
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
            Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } if tv_nsec < 1_000_000_000 => {
                let seconds = u64::from(tv_sec_hi) << 32 | u64::from(tv_sec_lo);
                state.presented = Some(Duration::new(seconds, tv_nsec));
            }
            Event::Ready => state.result = Some(Ok(())),
            Event::Failed { reason } => {
                state.result = Some(Err(match reason {
                    WEnum::Value(reason) => reason,
                    WEnum::Unknown(_) => FailureReason::Unknown,
                }));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_linux_buffer_params_v1::Event::Failed = event {
            state.import_failed = true;
        }
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxDmabufV1,
        _: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ExtImageCaptureSourceV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
