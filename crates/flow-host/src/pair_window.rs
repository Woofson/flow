//! The window that shows a code for pairing. It is opened from the icon of the host, and runs
//! in a program of its own, because only an administrator may pair on an installed host.

use std::{
    error::Error,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    num::NonZeroU32,
    rc::Rc,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    pairing::{LIFE, TRIES},
    rights::Rights,
};
use flow_draw::{
    canvas::{Area, Canvas, Colour, Fonts, Letters, Stroke},
    theme::*,
};
use softbuffer::{Context, Surface};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowId},
};

use crate::{
    keys::Keys,
    pairing::{Desk, Guest, Wishes},
    system,
};

const TITLE: &str = "Pair a new machine";
const WIDTH: f32 = 420.0;
const HEIGHT: f32 = 432.0;
const EDGE: f32 = 24.0;
const INNER: f32 = WIDTH - 2.0 * EDGE;
const LINE: f32 = 20.0;
/// Clients use this one if nobody says otherwise.
const USUAL_PORT: u16 = 47600;
/// The time that is left changes this often.
const TICK: Duration = Duration::from_millis(250);

/// What can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Control,
    Clipboard,
    Again,
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Code {
        code: String,
        left: Duration,
        tries: u32,
    },
    Paired {
        name: String,
        rights: Rights,
    },
    /// There is no code any more, and why.
    Over(String),
}

/// Where the other machine finds this one.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    At(String),
    /// The host listens only to programs on this machine.
    Here,
    Unknown,
}

impl Place {
    /// `listen` is where the host listens, if that is known, and `own` finds the address of
    /// this computer.
    fn new(listen: Option<SocketAddr>, own: impl Fn() -> Option<IpAddr>) -> Self {
        let listen = listen.unwrap_or((Ipv4Addr::UNSPECIFIED, USUAL_PORT).into());
        if listen.ip().is_loopback() {
            return Self::Here;
        }
        let any = listen.ip().is_unspecified();
        let ip = if any { own() } else { Some(listen.ip()) };
        ip.map_or(Self::Unknown, |ip| {
            Self::At(if listen.port() == USUAL_PORT {
                ip.to_string()
            } else {
                SocketAddr::new(ip, listen.port()).to_string()
            })
        })
    }
}

/// Everything that decides how the window looks.
#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    stage: Stage,
    place: Place,
    rights: Rights,
    under_mouse: Option<Spot>,
    /// Reached with the keyboard.
    focus: Option<Spot>,
}

impl View {
    /// In units of the design, in the order of the keyboard.
    fn spots(&self) -> Vec<(Spot, Area)> {
        let tick = |line: f32| Area::new(EDGE - 6.0, 292.0 + line * 30.0, INNER + 12.0, 28.0);
        let button = |right: f32, width: f32| {
            Area::new(WIDTH - EDGE - right - width, HEIGHT - 52.0, width, 32.0)
        };
        let close = (Spot::Close, button(0.0, 84.0));
        match self.stage {
            Stage::Code { .. } => vec![
                (Spot::Control, tick(0.0)),
                (Spot::Clipboard, tick(1.0)),
                close,
            ],
            Stage::Paired { .. } => vec![close],
            Stage::Over(_) => vec![(Spot::Again, button(92.0, 100.0)), close],
        }
    }

    fn at(&self, x: f32, y: f32) -> Option<Spot> {
        let inside = |a: &Area| (a.left..a.right).contains(&x) && (a.top..a.bottom).contains(&y);
        let found = self.spots().into_iter().find(|(_, area)| inside(area));
        found.map(|(spot, _)| spot)
    }

    /// What the keyboard reaches next.
    fn step(&mut self, back: bool) {
        let spots: Vec<_> = self.spots().into_iter().map(|(spot, _)| spot).collect();
        let now = self.focus.and_then(|f| spots.iter().position(|s| *s == f));
        let next = match (now, back) {
            (None, false) => 0,
            (None, true) => spots.len() - 1,
            (Some(at), false) => (at + 1) % spots.len(),
            (Some(at), true) => (at + spots.len() - 1) % spots.len(),
        };
        self.focus = spots.get(next).copied();
    }

    fn draw(&self, fonts: &Fonts, (width, height): (u32, u32), scale: f32) -> Canvas {
        let mut canvas = Canvas::new(width as usize, height as usize);
        let whole = Area::new(0.0, 0.0, width as f32, height as f32);
        canvas.fill(whole, 0.0, |_, _| (VOID, 1.0));
        // The desktop may give the window another size.
        let left = ((width as f32 - WIDTH * scale) / 2.0).max(0.0).round();
        let top = ((height as f32 - HEIGHT * scale) / 2.0).max(0.0).round();
        let mut pen = Pen {
            canvas,
            fonts,
            scale,
            corner: (left, top),
        };
        pen.canvas
            .logo(pen.place(Area::new(EDGE, 20.0, 32.0, 32.0)));
        pen.write(
            fonts.titles(17.0 * scale),
            TITLE,
            (EDGE + 44.0, 20.0),
            32.0,
            TEXT,
        );
        match &self.stage {
            Stage::Code { code, left, tries } => self.draw_code(&mut pen, code, *left, *tries),
            Stage::Paired { name, rights } => {
                let title = if name.is_empty() {
                    "Paired".to_owned()
                } else {
                    format!("Paired with {name}")
                };
                let text = format!("It may {}. You can change that later.", sentence(*rights));
                pen.result(GREEN, &CHECK, &title, &text);
            }
            Stage::Over(why) => pen.result(AMBER, &CROSS, "Not paired", why),
        }
        for (spot, area) in self.spots() {
            let (hot, focus) = (self.under_mouse == Some(spot), self.focus == Some(spot));
            match spot {
                Spot::Control => {
                    pen.tick(area, "Use the mouse and keyboard", self.rights.control, hot)
                }
                Spot::Clipboard => {
                    pen.tick(area, "Copy and paste text", self.rights.clipboard, hot)
                }
                Spot::Again => pen.button(area, "New code", true, hot),
                Spot::Close => {
                    let done = matches!(self.stage, Stage::Paired { .. });
                    let text = if matches!(self.stage, Stage::Code { .. }) {
                        "Cancel"
                    } else {
                        "Close"
                    };
                    pen.button(area, text, done, hot);
                }
            }
            if focus {
                let area = Area {
                    left: area.left - 2.0,
                    top: area.top - 2.0,
                    right: area.right + 2.0,
                    bottom: area.bottom + 2.0,
                };
                pen.border(area, 8.0, 1.5, AMBER);
            }
        }
        pen.canvas
    }

    fn draw_code(&self, pen: &mut Pen<'_>, code: &str, left: Duration, tries: u32) {
        let (fonts, scale) = (pen.fonts, pen.scale);
        let words = fonts.words(13.0 * scale);
        pen.write(
            words,
            "Type this code in Remote Client on the other machine.",
            (EDGE, 66.0),
            LINE,
            MUTED,
        );
        if self.place == Place::Here {
            let text = "The host was started for this machine only.";
            pen.write(fonts.words(12.0 * scale), text, (EDGE, 88.0), LINE, RED);
        }
        if let Place::At(address) = &self.place {
            pen.write(
                words,
                "The address of this one is",
                (EDGE, 88.0),
                LINE,
                MUTED,
            );
            let after = words.width("The address of this one is ") / scale + 2.0;
            let numbers = fonts.numbers(13.0 * scale);
            pen.write(numbers, address, (EDGE + after, 88.0), LINE, TEXT);
        }

        let field = Area::new(EDGE, 120.0, INNER, 88.0);
        pen.fill(field, 10.0, PANEL);
        pen.border(field, 10.0, 1.0, BORDER);
        let digits = fonts.numbers(46.0 * scale);
        let middle = WIDTH / 2.0 - digits.width(code) / scale / 2.0;
        pen.write(digits, code, (middle, field.top), 82.0, AMBER);
        // How much time is left.
        let part = (left.as_secs_f32() / LIFE.as_secs_f32()).clamp(0.0, 1.0);
        let track = Area::new(EDGE + 14.0, 196.0, INNER - 28.0, 3.0);
        pen.fill(track, 1.5, ACTIVE);
        let rest = Area {
            right: track.left + (track.right - track.left) * part,
            ..track
        };
        pen.fill(rest, 1.5, if left.as_secs() < 20 { RED } else { AMBER });

        let seconds = left.as_millis().div_ceil(1000);
        let time = format!("{}:{:02} left", seconds / 60, seconds % 60);
        pen.write(words, &time, (EDGE, 214.0), LINE, MUTED);
        if tries < TRIES {
            let text = match tries {
                1 => "Wrong code. 1 try left".to_owned(),
                _ => format!("Wrong code. {tries} tries left"),
            };
            let at = WIDTH - EDGE - words.width(&text) / scale;
            pen.write(words, &text, (at, 214.0), LINE, RED);
        }

        pen.write(
            fonts.titles(13.0 * scale),
            "The new machine may",
            (EDGE, 246.0),
            LINE,
            TEXT,
        );
        let always = "It can always see the screen and hear the sound.";
        pen.write(fonts.words(12.0 * scale), always, (EDGE, 266.0), LINE, DIM);
    }
}

/// For the end of "It may".
fn sentence(rights: Rights) -> &'static str {
    match (rights.control, rights.clipboard) {
        (true, true) => "use the mouse and keyboard, and copy and paste text",
        (true, false) => "use the mouse and keyboard, but not the clipboard",
        (false, true) => "watch, and copy and paste text",
        (false, false) => "only watch",
    }
}

const CHECK: [Stroke; 2] = [
    Stroke::Line([4.0, 12.0, 9.0, 17.0]),
    Stroke::Line([9.0, 17.0, 20.0, 6.0]),
];
const CROSS: [Stroke; 2] = [
    Stroke::Line([6.0, 6.0, 18.0, 18.0]),
    Stroke::Line([18.0, 6.0, 6.0, 18.0]),
];

/// Draws in units of the design.
struct Pen<'a> {
    canvas: Canvas,
    fonts: &'a Fonts,
    scale: f32,
    corner: (f32, f32),
}

impl Pen<'_> {
    fn place(&self, area: Area) -> Area {
        let (x, y) = self.corner;
        Area {
            left: x + area.left * self.scale,
            top: y + area.top * self.scale,
            right: x + area.right * self.scale,
            bottom: y + area.bottom * self.scale,
        }
    }

    fn fill(&mut self, area: Area, radius: f32, colour: Colour) {
        let area = self.place(area);
        self.canvas
            .fill(area, radius * self.scale, |_, _| (colour, 1.0));
    }

    fn border(&mut self, area: Area, radius: f32, width: f32, colour: Colour) {
        let (area, scale) = (self.place(area), self.scale);
        self.canvas
            .border(area, radius * scale, width * scale, colour, 1.0);
    }

    fn write(
        &mut self,
        letters: Letters<'_>,
        text: &str,
        (x, y): (f32, f32),
        height: f32,
        colour: Colour,
    ) {
        let at = (
            self.corner.0 + x * self.scale,
            self.corner.1 + y * self.scale,
        );
        self.canvas
            .write(letters, text, at, height * self.scale, colour);
    }

    fn strokes(&mut self, strokes: &[Stroke], (x, y): (f32, f32), size: f32, colour: Colour) {
        let at = (
            self.corner.0 + x * self.scale,
            self.corner.1 + y * self.scale,
        );
        let strokes = strokes.iter().map(|stroke| (*stroke, 1.0));
        self.canvas
            .icon(at, size * self.scale, 2.5, colour, strokes);
    }

    fn tick(&mut self, area: Area, text: &str, on: bool, hot: bool) {
        if hot {
            self.fill(area, 6.0, HEADER);
        }
        let square = Area::new(EDGE, area.top + 5.0, 18.0, 18.0);
        self.fill(square, 4.0, if on { AMBER } else { PANEL });
        self.border(square, 4.0, 1.0, if on { AMBER } else { DIM });
        if on {
            self.strokes(&CHECK, (square.left + 2.0, square.top + 2.0), 14.0, VOID);
        }
        let words = self.fonts.words(13.0 * self.scale);
        self.write(words, text, (EDGE + 28.0, area.top), 28.0, TEXT);
    }

    fn button(&mut self, area: Area, text: &str, main: bool, hot: bool) {
        let (back, front) = match (main, hot) {
            (true, false) => (AMBER, VOID),
            (true, true) => (hex(0xfbbf24), VOID),
            (false, false) => (PANEL, TEXT),
            (false, true) => (ACTIVE, TEXT),
        };
        self.fill(area, 6.0, back);
        if !main {
            self.border(area, 6.0, 1.0, BORDER);
        }
        let letters = self.fonts.titles(13.0 * self.scale);
        let width = letters.width(text) / self.scale;
        let left = (area.left + area.right - width) / 2.0;
        self.write(
            letters,
            text,
            (left, area.top),
            area.bottom - area.top,
            front,
        );
    }

    fn result(&mut self, colour: Colour, strokes: &[Stroke], title: &str, text: &str) {
        let ring = Area::new(WIDTH / 2.0 - 28.0, 96.0, 56.0, 56.0);
        self.border(ring, 28.0, 2.0, colour);
        self.strokes(strokes, (WIDTH / 2.0 - 14.0, 110.0), 28.0, colour);
        let (fonts, scale) = (self.fonts, self.scale);
        let mut top = 172.0;
        for (letters, text, line, colour, most) in [
            (fonts.titles(16.0 * scale), title, 24.0, TEXT, 3),
            (fonts.words(13.0 * scale), text, LINE, MUTED, 5),
        ] {
            for part in letters.wrap(text, INNER * scale, most) {
                let left = (WIDTH - letters.width(&part) / scale) / 2.0;
                self.write(letters, &part, (left, top), line, colour);
                top += line;
            }
            top += 8.0;
        }
    }
}

/// The address with which this computer reaches others. Nothing is sent.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // An address for documentation, which no computer has.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

/// A desk has ended: which one, and how.
struct Ended(usize, Result<Guest, String>);

struct Screen {
    window: Rc<Window>,
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
}

struct App {
    keys: Keys,
    news: EventLoopProxy<Ended>,
    fonts: Fonts,
    view: View,
    desk: Option<Arc<Desk>>,
    /// Counts the desks, so that an old one cannot say anything about a new one.
    number: usize,
    screen: Option<Screen>,
    mouse: (f64, f64),
    held: ModifiersState,
    error: Option<Box<dyn Error>>,
}

/// Shows the window until the user closes it.
pub fn run(keys: &Keys, listen: Option<SocketAddr>) -> Result<(), Box<dyn Error>> {
    let events = EventLoop::<Ended>::with_user_event().build()?;
    let mut app = App {
        keys: keys.clone(),
        news: events.create_proxy(),
        fonts: Fonts::new(),
        view: View {
            stage: Stage::Over(String::new()),
            place: Place::new(listen, own_address),
            rights: Rights::ALL,
            under_mouse: None,
            focus: None,
        },
        desk: None,
        number: 0,
        screen: None,
        mouse: (0.0, 0.0),
        held: ModifiersState::empty(),
        error: None,
    };
    app.begin();
    let result = events.run_app(&mut app);
    app.end();
    result?;
    app.error.map_or(Ok(()), Err)
}

impl App {
    /// Makes a new code.
    fn begin(&mut self) {
        self.end();
        let wishes = Wishes {
            name: None,
            rights: Some(self.view.rights),
        };
        self.view.stage = match self.open(wishes) {
            Ok(stage) => stage,
            Err(e) => Stage::Over(capital(&e.to_string())),
        };
        self.view.focus = None;
        self.redraw();
    }

    fn open(&mut self, wishes: Wishes) -> Result<Stage, Box<dyn Error>> {
        let desk = Arc::new(Desk::open(&self.keys, system::host_name(), wishes)?);
        self.number += 1;
        let (waiting, news, number) = (desk.clone(), self.news.clone(), self.number);
        thread::Builder::new()
            .name("pairing".into())
            .spawn(move || {
                let result = waiting.wait(|| false);
                let _ = news.send_event(Ended(number, result));
            })?;
        let stage = stage_of(&desk);
        self.desk = Some(desk);
        Ok(stage)
    }

    /// Nobody can use the code after this.
    fn end(&mut self) {
        if let Some(desk) = self.desk.take() {
            desk.close();
        }
    }

    fn redraw(&self) {
        if let Some(screen) = &self.screen {
            screen.window.request_redraw();
        }
    }

    fn scale(&self) -> f32 {
        let screen = self.screen.as_ref();
        screen.map_or(1.0, |s| s.window.scale_factor() as f32)
    }

    fn under_mouse(&self) -> Option<Spot> {
        let size = self.screen.as_ref()?.window.inner_size();
        let scale = self.scale();
        let place = |at: f64, room: u32, needed: f32| {
            let edge = ((room as f32 - needed * scale) / 2.0).max(0.0).round();
            (at as f32 - edge) / scale
        };
        self.view.at(
            place(self.mouse.0, size.width, WIDTH),
            place(self.mouse.1, size.height, HEIGHT),
        )
    }

    fn pick(&mut self, spot: Spot, events: &ActiveEventLoop) {
        match spot {
            Spot::Control => self.view.rights.control ^= true,
            Spot::Clipboard => self.view.rights.clipboard ^= true,
            Spot::Again => return self.begin(),
            Spot::Close => return events.exit(),
        }
        if let Some(desk) = &self.desk {
            desk.allow(self.view.rights);
        }
        self.redraw();
    }

    fn key(&mut self, key: &Key, events: &ActiveEventLoop) {
        match key {
            Key::Named(NamedKey::Escape) => events.exit(),
            Key::Named(NamedKey::Tab) => {
                self.view.step(self.held.shift_key());
                self.redraw();
            }
            Key::Named(NamedKey::Space | NamedKey::Enter) => {
                if let Some(spot) = self.view.focus {
                    self.pick(spot, events);
                }
            }
            _ => {}
        }
    }

    fn show(&mut self) -> Result<(), Box<dyn Error>> {
        let scale = self.scale();
        let Some(screen) = &mut self.screen else {
            return Ok(());
        };
        let size = screen.window.inner_size();
        let (Some(width), Some(height)) =
            (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        else {
            // It is minimized.
            return Ok(());
        };
        let picture = self
            .view
            .draw(&self.fonts, (size.width, size.height), scale);
        screen.surface.resize(width, height)?;
        let mut buffer = screen.surface.buffer_mut()?;
        let bytes = picture.bytes();
        for (to, [red, green, blue, _]) in buffer.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *to = u32::from_be_bytes([0, *red, *green, *blue]);
        }
        screen.window.pre_present_notify();
        buffer.present()?;
        Ok(())
    }

    fn create(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let about = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
            .with_resizable(false);
        let window = Rc::new(events.create_window(system::known_window(about))?);
        let context = Context::new(events.owned_display_handle())?;
        let surface = Surface::new(&context, window.clone())?;
        // Windows starts programs of administrators behind others, or minimized.
        window.set_minimized(false);
        window.focus_window();
        window.request_redraw();
        self.screen = Some(Screen { window, surface });
        Ok(())
    }
}

fn stage_of(desk: &Desk) -> Stage {
    Stage::Code {
        code: desk.code().to_string(),
        left: desk.left(),
        tries: desk.tries(),
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str() + "."
}

impl ApplicationHandler<Ended> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.screen.is_none()
            && let Err(e) = self.create(events)
        {
            self.error = Some(e);
            events.exit();
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, Ended(number, result): Ended) {
        if number != self.number || self.desk.is_none() {
            return;
        }
        self.end();
        self.view.stage = match result {
            Ok(guest) => Stage::Paired {
                name: guest.name,
                rights: guest.rights,
            },
            Err(why) => Stage::Over(capital(&why)),
        };
        self.view.focus = None;
        self.view.under_mouse = self.under_mouse();
        self.redraw();
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::RedrawRequested => {
                if let Err(e) = self.show() {
                    self.error = Some(e);
                    events.exit();
                }
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::ModifiersChanged(held) => self.held = held.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                // Holding a key must not switch a tick on and off.
                if !event.repeat {
                    self.key(&event.logical_key, events);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x, position.y);
                self.hover(self.under_mouse());
            }
            WindowEvent::CursorLeft { .. } => self.hover(None),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                self.view.focus = None;
                if let Some(spot) = self.under_mouse() {
                    self.pick(spot, events);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        let Some(desk) = &self.desk else {
            return events.set_control_flow(ControlFlow::Wait);
        };
        let new = stage_of(desk);
        if new != self.view.stage {
            let second = |stage: &Stage| match stage {
                Stage::Code { left, tries, .. } => (left.as_millis() / TICK.as_millis(), *tries),
                _ => (0, 0),
            };
            let changed = second(&new) != second(&self.view.stage);
            if changed {
                self.view.stage = new;
                self.redraw();
            }
        }
        events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TICK));
    }
}

impl App {
    fn hover(&mut self, spot: Option<Spot>) {
        if self.view.under_mouse == spot {
            return;
        }
        self.view.under_mouse = spot;
        if let Some(screen) = &self.screen {
            screen.window.set_cursor(match spot {
                Some(_) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            });
        }
        self.redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(stage: Stage) -> View {
        View {
            stage,
            place: Place::At("192.168.100.200:47601".into()),
            rights: Rights {
                control: true,
                clipboard: false,
            },
            under_mouse: None,
            focus: None,
        }
    }

    fn code(seconds: u64, tries: u32) -> Stage {
        Stage::Code {
            code: "482 913".into(),
            left: Duration::from_secs(seconds),
            tries,
        }
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn every_stage_can_be_drawn_in_every_size() {
        let fonts = Fonts::new();
        let rights = Rights::ALL;
        let stages = [
            ("code", code(103, 3)),
            ("last-try", code(9, 1)),
            (
                "paired",
                Stage::Paired {
                    name: "z13".into(),
                    rights,
                },
            ),
            (
                "long",
                Stage::Paired {
                    name: "W".repeat(64),
                    rights,
                },
            ),
            ("over", Stage::Over("There were 3 wrong codes.".into())),
        ];
        for (name, stage) in stages {
            let mut view = view(stage);
            view.step(false);
            if name == "last-try" {
                view.place = Place::Here;
            }
            for (width, height, scale) in [
                (420, 432, 1.0),
                (840, 864, 2.0),
                (1, 1, 1.0),
                (900, 300, 1.5),
            ] {
                let canvas = view.draw(&fonts, (width, height), scale);
                assert_eq!(canvas.bytes().len(), (width * height * 4) as usize);
                let folder = std::env::var_os("FLOW_PICTURES");
                if let Some(folder) = folder.filter(|_| width == 840) {
                    let folder = std::path::PathBuf::from(folder);
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let picture = [header.as_bytes(), &canvas.bytes()].concat();
                    std::fs::write(folder.join(format!("{name}.pam")), picture).unwrap();
                }
            }
        }
    }

    #[test]
    fn the_address_is_the_one_where_the_host_listens() {
        let own = || Some([10, 0, 0, 5].into());
        let at = |text: &str| Place::At(text.into());
        for (listen, place) in [
            ("0.0.0.0:47600", at("10.0.0.5")),
            ("[::]:47600", at("10.0.0.5")),
            ("0.0.0.0:5000", at("10.0.0.5:5000")),
            ("192.168.1.2:47600", at("192.168.1.2")),
            ("[fd00::1]:5000", at("[fd00::1]:5000")),
            ("127.0.0.1:47600", Place::Here),
            ("[::1]:5000", Place::Here),
        ] {
            assert_eq!(Place::new(Some(listen.parse().unwrap()), own), place);
        }
        assert_eq!(Place::new(None, own), at("10.0.0.5"));
        assert_eq!(Place::new(None, || None), Place::Unknown);
    }

    #[test]
    fn everything_can_be_reached_with_mouse_and_keyboard() {
        for stage in [code(5, 3), Stage::Over(String::new())] {
            let mut view = view(stage);
            let spots = view.spots();
            for (spot, area) in &spots {
                assert!(area.left >= 0.0 && area.right <= WIDTH && area.bottom <= HEIGHT);
                let middle = (
                    (area.left + area.right) / 2.0,
                    (area.top + area.bottom) / 2.0,
                );
                assert_eq!(view.at(middle.0, middle.1), Some(*spot));
                view.step(false);
                assert_eq!(view.focus, Some(*spot));
            }
            view.step(false);
            assert_eq!(view.focus, Some(spots[0].0));
            view.step(true);
            assert_eq!(view.focus, Some(spots[spots.len() - 1].0));
            assert_eq!(view.at(1.0, 1.0), None);
        }
    }
}
