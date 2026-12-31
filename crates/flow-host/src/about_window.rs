//! The window about this program. It is opened from the icon, and runs in a program of its own.
//! It needs no keys, so it never asks for an administrator.

use std::{
    error::Error,
    time::{Duration, Instant},
};

use flow_draw::{
    about::{self, About, COPIED, Facts, Row, SOURCE, Spot},
    canvas::{Canvas, Fonts},
    pen::{Pen, under},
    surface::Face,
    theme::*,
};
use flow_proto::control::{VERSION, Version};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowId},
};

use crate::{parts::PROGRAM, system};

const TITLE: &str = "About Remote Host";
const EDGE: f32 = 20.0;
const LINE: f32 = 20.0;
const WIDTH: f32 = about::WIDTH + 2.0 * EDGE;
/// Where it says what went wrong, or what is done. It has two lines.
const MESSAGE: f32 = EDGE + about::HEIGHT + 4.0;
const HEIGHT: f32 = MESSAGE + 2.0 * LINE + 8.0;
/// The second half of a double click is not for what has just appeared.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

fn facts() -> Facts {
    let cards = system::nvidia_cards();
    let graphics = match cards.is_empty() {
        true => "No NVIDIA card, which the host needs".into(),
        false => format!("{}, encodes with NVENC", cards.join(", ")),
    };
    let Version { major, minor } = VERSION;
    let row = |name: &str, value: String| -> Row { (name.into(), value) };
    Facts {
        computer: vec![
            row("System", system::system_details()),
            row("Graphics", graphics),
            row("Protocol", format!("{major}.{minor}")),
        ],
        others: None,
    }
}

/// For a report of a problem. It has no key, address or name of a computer.
fn report(facts: &Facts) -> String {
    let mut text = format!("{}: {}\n", PROGRAM.name, PROGRAM.version());
    for (name, value) in &facts.computer {
        text += &format!("{name}: {value}\n");
    }
    text
}

/// Everything that decides how the window looks.
struct View {
    about: About,
    facts: Facts,
    /// Whether it is good, and what it says.
    message: Option<(bool, String)>,
    under_mouse: Option<Spot>,
    /// Reached with the keyboard.
    focus: Option<Spot>,
}

impl View {
    fn new(facts: Facts) -> Self {
        Self {
            about: About::new(PROGRAM, (EDGE, EDGE)),
            facts,
            message: None,
            under_mouse: None,
            focus: None,
        }
    }

    fn at(&self, (x, y): (f32, f32)) -> Option<Spot> {
        let mut spots = self.about.spots().into_iter();
        let found = spots.find(|(_, area)| {
            (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y)
        });
        found.map(|(spot, _)| spot)
    }

    /// What the keyboard reaches next. The list moves along.
    fn step(&mut self, back: bool) {
        let spots = self.about.order();
        let now = spots.iter().position(|spot| Some(*spot) == self.focus);
        let next = match (now, back) {
            (None, false) => 0,
            (None, true) => spots.len() - 1,
            (Some(at), false) => (at + 1) % spots.len(),
            (Some(at), true) => (at + spots.len() - 1) % spots.len(),
        };
        self.focus = spots.get(next).copied();
        if let Some(spot) = self.focus {
            self.about.reveal(spot);
        }
    }

    /// The list has moved.
    fn moved(&mut self) {
        self.focus = self.focus.map(|spot| self.about.shown(spot));
    }

    fn draw(&self, fonts: &Fonts, size: (u32, u32), scale: f32) -> Canvas {
        let mut pen = Pen::new(fonts, size, (WIDTH, HEIGHT), scale);
        self.about.draw(&mut pen, &self.facts);
        for (spot, area) in self.about.spots() {
            let hot = self.under_mouse == Some(spot);
            self.about.draw_spot(&mut pen, spot, area, hot);
            if self.focus == Some(spot) {
                pen.focus(area);
            }
        }
        if let Some((good, text)) = &self.message {
            let words = fonts.words(13.0 * scale);
            let colour = if *good { theme().green } else { theme().red };
            let lines = words.wrap(text, about::WIDTH * scale, 2);
            for (line, text) in lines.iter().enumerate() {
                let place = (EDGE, MESSAGE + line as f32 * LINE);
                pen.write(words, text, place, LINE, colour);
            }
        }
        pen.canvas
    }
}

struct App {
    fonts: Fonts,
    view: View,
    screen: Option<Face>,
    mouse: (f64, f64),
    held: ModifiersState,
    /// When a click has opened something.
    turned: Option<Instant>,
    error: Option<Box<dyn Error>>,
}

/// Shows the window until the user closes it.
pub fn run() -> Result<(), Box<dyn Error>> {
    let events = EventLoop::new()?;
    let mut app = App {
        fonts: Fonts::new(),
        view: View::new(facts()),
        screen: None,
        mouse: (-1.0, -1.0),
        held: ModifiersState::empty(),
        turned: None,
        error: None,
    };
    events.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

impl App {
    fn create(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let about = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
            .with_resizable(false);
        let window = events.create_window(system::known_window(about))?;
        set_light(system::is_light(&window));
        let screen = Face::new(events, window)?;
        screen.window.set_minimized(false);
        screen.window.focus_window();
        self.screen = Some(screen);
        self.redraw();
        Ok(())
    }

    fn fail(&mut self, error: Box<dyn Error>, events: &ActiveEventLoop) {
        self.error = Some(error);
        events.exit();
    }

    fn under_mouse(&self) -> Option<Spot> {
        let screen = self.screen.as_ref()?;
        let place = under(self.mouse, screen.size(), (WIDTH, HEIGHT), screen.scale());
        self.view.at(place)
    }

    fn redraw(&mut self) {
        self.view.under_mouse = self.under_mouse();
        if let Some(screen) = &self.screen {
            screen.window.request_redraw();
            screen.window.set_cursor(match self.view.under_mouse {
                Some(_) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            });
        }
    }

    fn pick(&mut self, spot: Spot) {
        let Some(screen) = &self.screen else {
            return;
        };
        self.view.message = match spot {
            Spot::Source => system::open_link(SOURCE)
                .err()
                .map(|e| (false, format!("{SOURCE} cannot be opened. {e}"))),
            Spot::Copy => Some(
                match system::copy(&screen.window, &report(&self.view.facts)) {
                    Ok(()) => (true, COPIED.into()),
                    Err(e) => (false, format!("Nothing was copied: {e}")),
                },
            ),
            _ => None,
        };
        if spot.turns() {
            self.turned = Some(Instant::now());
        }
        let next = self.view.about.pick(spot, &self.fonts);
        self.view.focus = self.view.focus.map(|_| next);
        self.redraw();
    }

    fn key(&mut self, event: &KeyEvent, events: &ActiveEventLoop) {
        let Key::Named(key) = event.logical_key else {
            return;
        };
        match key {
            key if self.view.about.key(key) => self.view.moved(),
            // Holding one of the others must not do it again and again.
            _ if event.repeat => return,
            NamedKey::Escape if self.view.about.is_reading() => return self.pick(Spot::Parts),
            NamedKey::Escape => return events.exit(),
            NamedKey::Tab => self.view.step(self.held.shift_key()),
            NamedKey::ArrowDown | NamedKey::ArrowRight => self.view.step(false),
            NamedKey::ArrowUp | NamedKey::ArrowLeft => self.view.step(true),
            NamedKey::Enter | NamedKey::Space => {
                if let Some(spot) = self.view.focus {
                    return self.pick(spot);
                }
            }
            _ => return,
        }
        self.redraw();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.screen.is_none()
            && let Err(e) = self.create(events)
        {
            self.fail(e, events);
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => events.exit(),
            WindowEvent::RedrawRequested => {
                let (view, fonts) = (&self.view, &self.fonts);
                let result = self.screen.as_mut().map_or(Ok(()), |screen| {
                    screen.show(|size, scale| view.draw(fonts, size, scale))
                });
                if let Err(e) = result {
                    self.fail(e, events);
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                set_light(theme == winit::window::Theme::Light);
                self.redraw();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::ModifiersChanged(held) => self.held = held.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => self.key(&event, events),
            WindowEvent::CursorMoved { position, .. } => {
                self.mouse = (position.x, position.y);
                if self.under_mouse() != self.view.under_mouse {
                    self.redraw();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse = (-1.0, -1.0);
                self.redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.view.about.wheel(delta) {
                    self.view.moved();
                    self.redraw();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if self.turned.is_some_and(|at| at.elapsed() < DOUBLE_CLICK) {
                    return;
                }
                if let Some(spot) = self.under_mouse() {
                    self.view.focus = None;
                    self.pick(spot);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_has_no_name_of_this_computer() {
        let report = report(&facts());
        println!("{report}");
        assert_eq!(report.lines().count(), 4);
        assert!(report.starts_with("Remote Host: ") && report.contains("\nSystem: "));
        let computer = system::host_name();
        // Some are called like their system.
        if !system::system_details().contains(&computer) {
            assert!(!report.contains(&computer));
        }
    }

    #[test]
    fn the_keyboard_goes_around() {
        let mut view = View::new(Facts::default());
        view.about.pick(Spot::Tab(true), &Fonts::new());
        let all = view.about.order();
        for spot in all.iter().chain(&all[..1]) {
            view.step(false);
            assert_eq!(view.focus, Some(*spot));
            assert!(view.about.spots().iter().any(|(shown, _)| shown == spot));
        }
        view.step(true);
        assert_eq!(view.focus, all.last().copied());
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn it_can_be_drawn_in_every_size() {
        let fonts = Fonts::new();
        let mut first = View::new(facts());
        first.message = Some((true, COPIED.into()));
        let mut parts = View::new(facts());
        parts.about.pick(Spot::Tab(true), &fonts);
        parts.message = Some((false, "A long reason why that did not work. ".repeat(9)));
        let mut licence = View::new(facts());
        licence.about.pick(Spot::Part(3), &fonts);
        for (name, view) in [("first", first), ("parts", parts), ("licence", licence)] {
            let (wide, high) = (WIDTH as u32, HEIGHT as u32);
            for (width, height, scale) in
                [(wide, high, 1.0), (2 * wide, 2 * high, 2.0), (1, 1, 1.0)]
            {
                let bytes = view.draw(&fonts, (width, height), scale).bytes();
                assert_eq!(bytes.len(), (width * height * 4) as usize);
                let folder = std::env::var_os("FLOW_PICTURES");
                if let Some(folder) = folder.filter(|_| scale == 2.0) {
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let file = std::path::Path::new(&folder).join(format!("host-about-{name}.pam"));
                    std::fs::write(file, [header.as_bytes(), &bytes].concat()).unwrap();
                }
            }
        }
    }
}
