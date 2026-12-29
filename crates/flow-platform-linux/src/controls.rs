//! The mouse and keyboard that clients use.
//!
//! The mouse belongs to Hyprland's own protocol for virtual ones: it needs no rights, its
//! movement is not accelerated a second time, and places are on one output only. The
//! keyboard comes from the kernel, because Hyprland leaves the keys of its virtual
//! keyboards held when the program that made one is killed. The kernel releases them.

use std::{fmt, io, time::Duration};

use evdev::{AttributeSet, EventType, InputEvent, KeyCode, uinput::VirtualDevice};
use flow_core::input::{Controls, MAX_KEY};
use flow_proto::input::{Button, WHEEL_STEP};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::{self, WlOutput},
        wl_pointer::{Axis, AxisSource, ButtonState},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

use crate::{
    capture,
    grip::{self, Grip},
    hyprland::{self, Hyprland, Monitor, Point},
    now,
    wayland::{self, wayland},
};

/// How far programs scroll for one step of a wheel, as with a real mouse.
const SCROLL: f64 = 15.0;
const PLACES: u32 = 65535;
/// A few pixels on any screen.
const STEP: u16 = 400;
/// How often we look where the pointer really is, while it moves.
const CHECK: Duration = Duration::from_millis(50);
/// The same while a program holds the mouse. This moves the pointer a little once the
/// program has let go, so it is done less often.
const CHECK_HELD: Duration = Duration::from_millis(200);

#[derive(Debug)]
pub enum Error {
    Desktop(capture::Error),
    /// The kernel does not let us make a keyboard.
    Keyboard(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Desktop(e) => write!(f, "{e}"),
            Self::Keyboard(e) => write!(f, "cannot use /dev/uinput for a keyboard: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<capture::Error> for Error {
    fn from(e: capture::Error) -> Self {
        Self::Desktop(e)
    }
}

impl From<hyprland::Error> for Error {
    fn from(e: hyprland::Error) -> Self {
        Self::Desktop(e.into())
    }
}

#[derive(Default)]
struct State {
    outputs: Vec<(u32, String)>,
}

/// A mouse on one output, and a keyboard. Dropping it takes both away, and Hyprland and
/// the kernel then release what is held.
pub struct DesktopControls {
    hyprland: Hyprland,
    monitor: Monitor,
    connection: Connection,
    queue: EventQueue<State>,
    mouse: ZwlrVirtualPointerV1,
    keyboard: VirtualDevice,
    /// The pointer was on our screen at some time, so that keys go to a window there.
    inside: bool,
    checked: Duration,
    grip: Grip,
    held: Box<dyn FnMut(bool) + Send>,
}

impl DesktopControls {
    /// `held` hears when a program takes the mouse for itself, and when it lets go.
    pub fn new(
        hyprland: &Hyprland,
        output: &str,
        held: impl FnMut(bool) + Send + 'static,
    ) -> Result<Self, Error> {
        let monitors = hyprland.monitors()?;
        let monitor = monitors.into_iter().find(|m| m.name == output);
        let missing = || capture::Error::NoOutput(output.to_owned());
        let monitor = monitor.ok_or_else(missing)?;

        let connection = wayland::connect(hyprland)?;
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
        let wl_output = outputs.iter().find(|o| Some(o.0) == id).map(|o| &o.1);
        let wl_output = wl_output.ok_or_else(missing)?;
        let mice: ZwlrVirtualPointerManagerV1 =
            globals.bind(&handle, 2..=2, ()).map_err(wayland)?;
        let mouse = mice.create_virtual_pointer_with_output(None, Some(wl_output), &handle, ());
        queue.roundtrip(&mut state).map_err(wayland)?;

        Ok(Self {
            hyprland: hyprland.clone(),
            monitor,
            connection,
            queue,
            mouse,
            keyboard: keyboard().map_err(Error::Keyboard)?,
            inside: false,
            checked: Duration::ZERO,
            grip: Grip::default(),
            held: Box::new(held),
        })
    }

    /// Before the first input, the user of this computer has the pointer elsewhere, and
    /// keys would go to one of their windows.
    fn enter(&mut self) -> Result<(), Error> {
        if self.inside {
            return Ok(());
        }
        self.jump(u16::MAX / 2, u16::MAX / 2)
    }

    fn jump(&mut self, x: u16, y: u16) -> Result<(), Error> {
        if !self.inside {
            // Hyprland 0.57 gives the keyboard to the window under the pointer only after a
            // second movement, to another place and soon after the first one.
            let close = if x > u16::MAX / 2 { x - STEP } else { x + STEP };
            self.mouse
                .motion_absolute(millis(), close.into(), y.into(), PLACES, PLACES);
            self.mouse.frame();
        }
        self.inside = true;
        self.mouse
            .motion_absolute(millis(), x.into(), y.into(), PLACES, PLACES);
        self.send()
    }

    /// Whether it is time to look at the pointer again.
    fn is_time(&mut self, every: Duration) -> bool {
        let now = now();
        let time = now.saturating_sub(self.checked) >= every;
        if time {
            self.checked = now;
        }
        time
    }

    /// Where the pointer is now.
    fn seen(&mut self) -> Result<Point, Error> {
        // The answer comes from another socket, so Hyprland has to be done with this one
        // first.
        self.queue
            .roundtrip(&mut State::default())
            .map_err(wayland)?;
        Ok(self.hyprland.cursor()?)
    }

    fn tell(&mut self, news: Option<bool>) {
        if let Some(held) = news {
            (self.held)(held);
        }
    }

    /// The screen can get another size at any time.
    fn look_at_screen(&mut self) -> Result<(), Error> {
        let monitors = self.hyprland.monitors()?;
        if let Some(now) = monitors.into_iter().find(|m| m.name == self.monitor.name) {
            self.monitor = now;
        }
        Ok(())
    }

    /// Asks for a place close by. The pointer only goes there if no program holds the mouse.
    fn check_held(&mut self) -> Result<(), Error> {
        self.look_at_screen()?;
        let (width, height) = self.monitor.logical_size();
        let middle = Point {
            x: self.monitor.x + width / 2,
            y: self.monitor.y + height / 2,
        };
        let from = self.seen()?;
        if !self.monitor.contains(from) {
            return self.jump(u16::MAX / 2, u16::MAX / 2);
        }
        let asked = grip::nudge(from, middle);
        let part = |v: i32| u32::try_from(v).unwrap_or(0);
        self.mouse.motion_absolute(
            millis(),
            part(asked.x - self.monitor.x),
            part(asked.y - self.monitor.y),
            part(width),
            part(height),
        );
        self.send()?;
        let seen = self.seen()?;
        let news = self.grip.look_after_nudge(asked, seen);
        self.tell(news);
        Ok(())
    }

    /// The same place on the desktop.
    fn point(&self, x: u16, y: u16) -> Point {
        let (width, height) = self.monitor.logical_size();
        let part = |v: u16, len: i32| (f64::from(v) / f64::from(PLACES) * f64::from(len)) as i32;
        Point {
            x: self.monitor.x + part(x, width),
            y: self.monitor.y + part(y, height),
        }
    }

    fn send(&mut self) -> Result<(), Error> {
        self.mouse.frame();
        self.connection.flush().map_err(wayland)?;
        // Nothing is expected, but unread events would pile up, and errors come this way.
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        let mut state = State::default();
        self.queue.dispatch_pending(&mut state).map_err(wayland)?;
        Ok(())
    }
}

/// On the clock of all other events here. It wraps around, as Wayland wants it.
fn millis() -> u32 {
    now().as_millis() as u32
}

fn keyboard() -> io::Result<VirtualDevice> {
    let keys: AttributeSet<KeyCode> = (1..=MAX_KEY).map(KeyCode).collect();
    VirtualDevice::builder()?
        .name("Remote Host keyboard")
        .with_keys(&keys)?
        .build()
}

impl Controls for DesktopControls {
    type Error = Error;

    fn key(&mut self, code: u16, down: bool) -> Result<(), Error> {
        if down {
            self.enter()?;
        }
        let event = InputEvent::new(EventType::KEY.0, code, down.into());
        self.keyboard.emit(&[event]).map_err(Error::Keyboard)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), Error> {
        // From linux/input-event-codes.h.
        let code = match button {
            Button::Left => 0x110,
            Button::Right => 0x111,
            Button::Middle => 0x112,
            Button::Back => 0x113,
            Button::Forward => 0x114,
        };
        let state = if down {
            self.enter()?;
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        self.mouse.button(millis(), code, state);
        self.send()
    }

    fn wheel(&mut self, x: i16, y: i16) -> Result<(), Error> {
        self.enter()?;
        for (axis, by) in [(Axis::HorizontalScroll, x), (Axis::VerticalScroll, y)] {
            if by == 0 {
                continue;
            }
            let length = f64::from(by) / f64::from(WHEEL_STEP) * SCROLL;
            if by % WHEEL_STEP == 0 {
                let steps = (by / WHEEL_STEP).into();
                self.mouse.axis_discrete(millis(), axis, length, steps);
            } else {
                self.mouse.axis(millis(), axis, length);
            }
            self.mouse.axis_source(AxisSource::Wheel);
        }
        self.send()
    }

    fn move_to(&mut self, x: u16, y: u16) -> Result<(), Error> {
        self.jump(x, y)?;
        if self.is_time(CHECK) {
            let seen = self.seen()?;
            if !grip::near(self.point(x, y), seen) {
                self.look_at_screen()?;
            }
            let news = self.grip.look(self.point(x, y), seen);
            self.tell(news);
        }
        Ok(())
    }

    fn move_by(&mut self, x: f64, y: f64) -> Result<(), Error> {
        self.enter()?;
        self.mouse.motion(millis(), x, y);
        self.send()?;
        if self.grip.is_held() {
            if self.is_time(CHECK_HELD) {
                self.check_held()?;
            }
        } else if self.is_time(CHECK) {
            // The user has chosen movement, but nothing keeps the pointer from leaving.
            let seen = self.seen()?;
            if !self.monitor.contains(seen) {
                self.look_at_screen()?;
                if !self.monitor.contains(seen) {
                    self.jump(u16::MAX / 2, u16::MAX / 2)?;
                }
            }
        }
        Ok(())
    }
}

impl Drop for DesktopControls {
    fn drop(&mut self) {
        self.mouse.destroy();
        let _ = self.connection.flush();
    }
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

delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);
