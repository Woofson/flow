//! A moving test picture that covers one output, for tests and measurements.
//!
//! It takes no mouse input, and the keyboard only to measure the delay of keys. Each
//! picture shows its number as 16 black or white cells, at the top and again at the
//! bottom. A recording can then be checked for torn, repeated and missing pictures.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::FileExt},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flow_core::key_test::{KEY, SPOT};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_callback::{self, WlCallback},
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_region::WlRegion,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use crate::{
    capture::Error,
    hyprland::Hyprland,
    wayland::{self, Stop, wayland},
};

const BUFFERS: usize = 3;
const BACKGROUND: u32 = 0x0020_3060;
const COLOURS: [u32; 6] = [0xff4040, 0x40ff40, 0x4040ff, 0xffff40, 0xff40ff, 0xffffff];

/// Shown until this value is dropped.
pub struct TestPicture {
    stop: Stop,
    drawn: Arc<AtomicU64>,
    thread: Option<JoinHandle<Result<(), Error>>>,
}

impl TestPicture {
    /// With `keys`, it takes the keyboard, and a spot on it changes between black and white
    /// each time that [`KEY`] is pressed.
    pub fn show(hyprland: &Hyprland, output: &str, keys: bool) -> Result<Self, Error> {
        let monitors = hyprland.monitors()?;
        let monitor = monitors.iter().find(|m| m.name == output);
        let monitor = monitor.ok_or_else(|| Error::NoOutput(output.to_owned()))?;
        let size = (monitor.width as usize, monitor.height as usize);
        let connection = wayland::connect(hyprland)?;
        let stop = Stop::new().map_err(Error::Io)?;
        let drawn = Arc::new(AtomicU64::new(0));
        let thread = thread::Builder::new().name("test-picture".into()).spawn({
            let (output, stop, drawn) = (output.to_owned(), stop.clone(), Arc::clone(&drawn));
            move || draw(&connection, &output, size, keys, &stop, &drawn)
        });
        Ok(Self {
            stop,
            drawn,
            thread: Some(thread.map_err(Error::Io)?),
        })
    }

    /// How many pictures were sent to Hyprland so far.
    pub fn drawn(&self) -> u64 {
        self.drawn.load(Ordering::Relaxed)
    }

    /// Takes the picture away and reports what went wrong, if anything did.
    pub fn finish(mut self) -> Result<(), Error> {
        self.stop.stop();
        match self.thread.take().map(JoinHandle::join) {
            Some(Ok(result)) => result,
            _ => Err(Error::Ended),
        }
    }
}

impl Drop for TestPicture {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct State {
    outputs: Vec<(u32, String)>,
    free: [bool; BUFFERS],
    /// Hyprland is ready for the next picture.
    due: bool,
    configured: bool,
    closed: bool,
    /// The colour of the spot.
    white: bool,
}

fn draw(
    connection: &Connection,
    output: &str,
    (width, height): (usize, usize),
    keys: bool,
    stop: &Stop,
    drawn: &AtomicU64,
) -> Result<(), Error> {
    let (globals, mut queue) = registry_queue_init::<State>(connection).map_err(wayland)?;
    let handle = queue.handle();
    let mut state = State {
        outputs: Vec::new(),
        free: [true; BUFFERS],
        due: true,
        configured: false,
        closed: false,
        white: false,
    };
    let outputs: Vec<(u32, WlOutput)> = globals
        .contents()
        .clone_list()
        .into_iter()
        .filter(|g| g.interface == "wl_output" && g.version >= 4)
        .map(|g| (g.name, globals.registry().bind(g.name, 4, &handle, g.name)))
        .collect();
    queue.roundtrip(&mut state).map_err(wayland)?;
    let id = state.outputs.iter().find(|o| o.1 == output).map(|o| o.0);
    let wl_output = outputs.iter().find(|o| Some(o.0) == id).map(|o| &o.1);
    let wl_output = wl_output.ok_or_else(|| Error::NoOutput(output.to_owned()))?;

    let compositor: WlCompositor = globals.bind(&handle, 4..=4, ()).map_err(wayland)?;
    let shm: WlShm = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
    let shell: ZwlrLayerShellV1 = globals.bind(&handle, 1..=4, ()).map_err(wayland)?;

    let stride = width * 4;
    let size = stride * height;
    let memory = rustix::fs::memfd_create("flow-test", rustix::fs::MemfdFlags::CLOEXEC);
    let memory = File::from(memory.map_err(|e| Error::Io(e.into()))?);
    memory.set_len((size * BUFFERS) as u64).map_err(Error::Io)?;
    let pool = shm.create_pool(memory.as_fd(), (size * BUFFERS) as i32, &handle, ());
    let buffers: Vec<WlBuffer> = (0..BUFFERS)
        .map(|i| {
            let (w, h) = (width as i32, height as i32);
            let format = wl_shm::Format::Xrgb8888;
            pool.create_buffer((i * size) as i32, w, h, stride as i32, format, &handle, i)
        })
        .collect();
    // Every row of a band is the same, so one row describes it.
    let fill = |buffer: usize, y: usize, rows: usize, row: &[u32]| {
        let row: Vec<u8> = row.iter().flat_map(|p| p.to_ne_bytes()).collect();
        let at = buffer * size + y * stride;
        memory.write_all_at(&row.repeat(rows), at as u64)
    };
    for i in 0..BUFFERS {
        fill(i, 0, height, &vec![BACKGROUND; width]).map_err(Error::Io)?;
    }

    let surface = compositor.create_surface(&handle, ());
    let nothing = compositor.create_region(&handle, ());
    surface.set_input_region(Some(&nothing));
    let name = "flow-test-picture".to_owned();
    let layer =
        shell.get_layer_surface(&surface, Some(wl_output), Layer::Overlay, name, &handle, ());
    layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
    layer.set_exclusive_zone(-1);
    let keyboard = if keys {
        let seat: WlSeat = globals.bind(&handle, 1..=1, ()).map_err(wayland)?;
        // Like a full-screen game, so that the desktop passes the keys on in the same way.
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        Some(seat.get_keyboard(&handle, ()))
    } else {
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        None
    };
    surface.commit();
    let deadline = Some(Instant::now() + Duration::from_secs(3));
    if !wayland::wait(connection, &mut queue, &mut state, stop, deadline, |s| {
        s.configured
    })? {
        return Err(Error::Ended);
    }

    // Positions are for 1920x1080 and scaled to the real size.
    let (sx, sy) = (|v: usize| v * width / 1920, |v: usize| v * height / 1080);
    let mut row = vec![0; width];
    for number in 0usize.. {
        let ready = |s: &State| s.closed || (s.due && s.free.contains(&true));
        if !wayland::wait(connection, &mut queue, &mut state, stop, None, ready)? || state.closed {
            break;
        }
        let Some(buffer) = state.free.iter().position(|f| *f) else {
            continue;
        };
        for (i, colour) in COLOURS.into_iter().enumerate() {
            let x = number * sx(6 + i * 3) % (width - sx(200));
            row.fill(BACKGROUND);
            row[x..x + sx(200)].fill(colour);
            fill(buffer, sy(150 + i * 130), sy(110), &row).map_err(Error::Io)?;
        }
        row.fill(BACKGROUND);
        for bit in 0..16 {
            let colour = if number >> bit & 1 == 1 { 0xffffff } else { 0 };
            row[sx(bit * 100)..sx(bit * 100 + 100)].fill(colour);
        }
        if keyboard.is_some() {
            let [left, _, wide, _] = SPOT.map(|v| v as usize);
            let colour = if state.white { 0xffffff } else { 0 };
            row[sx(left)..sx(left + wide)].fill(colour);
        }
        for y in [20, 980] {
            fill(buffer, sy(y), sy(80), &row).map_err(Error::Io)?;
        }
        state.free[buffer] = false;
        state.due = false;
        surface.attach(Some(&buffers[buffer]), 0, 0);
        surface.damage_buffer(0, 0, width as i32, height as i32);
        surface.frame(&handle, ());
        surface.commit();
        drawn.fetch_add(1, Ordering::Relaxed);
    }
    layer.destroy();
    surface.destroy();
    let _ = connection.flush();
    Ok(())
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

impl Dispatch<WlBuffer, usize> for State {
    fn event(
        state: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.free[*index] = true;
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.due = true;
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(KeyState::Pressed),
            ..
        } = event
            && key == u32::from(KEY)
        {
            state.white = !state.white;
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                state.configured = true;
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

delegate_noop!(State: WlCompositor);
delegate_noop!(State: WlRegion);
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ZwlrLayerShellV1);
