//! The window with the settings. It is a program of its own, so that it can be open beside
//! the picture of a host. Every choice is saved at once.

use std::{
    error::Error,
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use flow_draw::{
    canvas::{Area, Canvas, Fonts},
    pen::{Pen, under},
    surface::Face,
    theme::*,
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, MouseButton, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowId},
};

use crate::{
    light,
    settings::{self, HandOver},
    system,
};

const TITLE: &str = "Remote Client - Settings";
const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 460.0;
const EDGE: f32 = 24.0;
const INNER: f32 = WIDTH - 2.0 * EDGE;
const LINE: f32 = 20.0;
const GAP: f32 = 8.0;
const WAYS: f32 = 148.0;
const THEME: f32 = 264.0;
const MESSAGE: f32 = 348.0;

/// The settings window that this program has opened, if any.
#[derive(Default)]
pub struct Opened {
    program: Option<Child>,
}

impl Opened {
    /// Opens it. One that is open already may be behind something, so a new one takes its
    /// place. Nothing is lost, because every choice is saved at once.
    pub fn open(&mut self, folder: &Path) -> io::Result<()> {
        self.close();
        let mut command = Command::new(std::env::current_exe()?);
        command.args(["settings", "--settings"]).arg(folder);
        command.stdin(Stdio::null()).stdout(Stdio::null());
        system::keep_apart(&mut command);
        self.program = Some(command.spawn()?);
        Ok(())
    }

    pub fn close(&mut self) {
        if let Some(mut program) = self.program.take() {
            let _ = program.kill();
            let _ = program.wait();
        }
    }
}

impl Drop for Opened {
    /// On Windows, it also has the pipe to the window with the machines, which waits until
    /// nobody has it any more.
    fn drop(&mut self) {
        self.close();
    }
}

/// What can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Way(HandOver),
    /// Light or not, or like the desktop.
    Theme(Option<bool>),
    Close,
}

/// Everything that decides how the window looks.
#[derive(Default)]
struct View {
    way: HandOver,
    /// What the user has picked: light or not, or like the desktop.
    light: Option<bool>,
    /// What went wrong.
    trouble: Option<String>,
    under_mouse: Option<Spot>,
    /// Reached with the keyboard.
    focus: Option<Spot>,
}

impl View {
    /// In units of the design, in the order of the keyboard.
    fn spots() -> Vec<(Spot, Area)> {
        let mut spots = Vec::new();
        for (at, way) in HandOver::ALL.into_iter().enumerate() {
            let area = Area::new(EDGE, WAYS + at as f32 * 30.0, INNER, 28.0);
            spots.push((Spot::Way(way), area));
        }
        let wide = (INNER + GAP) / 3.0;
        for (at, light) in [None, Some(true), Some(false)].into_iter().enumerate() {
            let area = Area::new(EDGE + at as f32 * wide, THEME + 30.0, wide - GAP, 36.0);
            spots.push((Spot::Theme(light), area));
        }
        let close = Area::new(WIDTH - EDGE - 84.0, HEIGHT - 52.0, 84.0, 32.0);
        spots.push((Spot::Close, close));
        spots
    }

    fn at((x, y): (f32, f32)) -> Option<Spot> {
        let inside = |a: &Area| (a.left..a.right).contains(&x) && (a.top..a.bottom).contains(&y);
        let found = Self::spots().into_iter().find(|(_, area)| inside(area));
        found.map(|(spot, _)| spot)
    }

    fn step(&mut self, back: bool) {
        let spots = Self::spots();
        let now = spots.iter().position(|(s, _)| Some(*s) == self.focus);
        let next = match (now, back) {
            (None, false) => 0,
            (None, true) => spots.len() - 1,
            (Some(at), false) => (at + 1) % spots.len(),
            (Some(at), true) => (at + spots.len() - 1) % spots.len(),
        };
        self.focus = spots.get(next).map(|(spot, _)| *spot);
    }

    fn draw(&self, fonts: &Fonts, size: (u32, u32), scale: f32) -> Canvas {
        let mut pen = Pen::new(fonts, size, (WIDTH, HEIGHT), scale);
        pen.header(EDGE, "Settings");
        let titles = fonts.titles(15.0 * scale);
        let text = theme().text;
        pen.write(titles, "Mouse and keyboard", (EDGE, 72.0), LINE, text);
        let about = "Ctrl+Alt+Shift+Z or the arrow in the toolbar takes them back from the host. \
                     The host gets them again with:";
        pen.paragraph(about, (EDGE, 98.0), INNER, theme().muted);
        pen.write(titles, "Theme", (EDGE, THEME), LINE, text);
        for (spot, area) in Self::spots() {
            let hot = self.under_mouse == Some(spot);
            match spot {
                Spot::Way(way) => pen.radio(area, name(way), self.way == way, hot),
                Spot::Theme(light) => {
                    let text = match light {
                        None => "Like the desktop",
                        Some(true) => "Light",
                        Some(false) => "Dark",
                    };
                    pen.choice(area, text, self.light == light, hot);
                }
                Spot::Close => pen.button(area, "Close", true, hot),
            }
            if self.focus == Some(spot) {
                pen.focus(area);
            }
        }
        if let Some(trouble) = &self.trouble {
            let words = fonts.words(13.0 * scale);
            let lines = words.wrap(trouble, INNER * scale, 2);
            for (line, text) in lines.iter().enumerate() {
                let top = MESSAGE + line as f32 * LINE;
                pen.write(words, text, (EDGE, top), LINE, theme().red);
            }
        }
        pen.canvas
    }
}

fn name(way: HandOver) -> &'static str {
    match way {
        HandOver::Click => "One click in the picture, or the toolbar",
        HandOver::DoubleClick => "A double click in the picture, or the toolbar",
        HandOver::Toolbar => "Only the toolbar",
    }
}

struct App {
    folder: PathBuf,
    fonts: Fonts,
    view: View,
    screen: Option<Face>,
    /// Whether the desktop is light.
    desktop: bool,
    mouse: (f64, f64),
    held: ModifiersState,
    error: Option<Box<dyn Error>>,
}

/// Shows the settings until the user closes the window.
pub fn run(folder: PathBuf) -> Result<(), Box<dyn Error>> {
    system::create_private_folder(&folder)?;
    system::leave_own_terminal();
    let events = EventLoop::new()?;
    let mut app = App {
        folder,
        fonts: Fonts::new(),
        view: View::default(),
        screen: None,
        desktop: false,
        mouse: (-1.0, -1.0),
        held: ModifiersState::empty(),
        error: None,
    };
    events.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

impl App {
    /// Another window can have changed something meanwhile.
    fn load(&mut self) {
        self.view.way = settings::hand_over(&self.folder);
        self.view.light = light::picked(&self.folder);
        if let Some(screen) = &self.screen {
            self.desktop = light::dress(&screen.window, &self.folder);
        }
    }

    fn create(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let about = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
            .with_resizable(false);
        let window = events.create_window(system::known_window(about))?;
        let screen = Face::new(events, window)?;
        screen.window.set_minimized(false);
        screen.window.focus_window();
        self.screen = Some(screen);
        self.load();
        self.redraw();
        Ok(())
    }

    fn under_mouse(&self) -> Option<Spot> {
        let screen = self.screen.as_ref()?;
        let place = under(self.mouse, screen.size(), (WIDTH, HEIGHT), screen.scale());
        View::at(place)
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

    fn pick(&mut self, spot: Spot, events: &ActiveEventLoop) {
        let saved = match (spot, &self.screen) {
            (Spot::Close, _) => return events.exit(),
            (Spot::Way(way), _) => settings::keep_hand_over(&self.folder, way),
            (Spot::Theme(light), Some(screen)) => {
                light::choose(&screen.window, &self.folder, light, self.desktop)
            }
            (Spot::Theme(_), None) => Ok(()),
        };
        let trouble = |e| format!("This cannot be saved. {e}");
        self.view.trouble = saved.err().map(trouble);
        // Shows what counts, also if it was not saved.
        self.view.way = settings::hand_over(&self.folder);
        self.view.light = light::picked(&self.folder);
        self.redraw();
    }

    fn key(&mut self, event: &KeyEvent, events: &ActiveEventLoop) {
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => events.exit(),
            Key::Named(NamedKey::Tab) => self.view.step(self.held.shift_key()),
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => self.view.step(false),
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowLeft) => self.view.step(true),
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                if let Some(spot) = self.view.focus {
                    return self.pick(spot, events);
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
            self.error = Some(e);
            events.exit();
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
                    self.error = Some(e);
                    events.exit();
                }
            }
            WindowEvent::ThemeChanged(_) | WindowEvent::Focused(true) => {
                self.load();
                self.redraw();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::ModifiersChanged(held) => self.held = held.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed && !event.repeat => self.key(&event, events),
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
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(spot) = self.under_mouse() {
                    self.view.focus = None;
                    self.pick(spot, events);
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
    fn everything_can_be_reached_and_nothing_overlaps() {
        let spots = View::spots();
        for (at, (spot, area)) in spots.iter().enumerate() {
            assert!(area.right <= WIDTH && area.bottom <= HEIGHT);
            let middle = (
                (area.left + area.right) / 2.0,
                (area.top + area.bottom) / 2.0,
            );
            assert_eq!(View::at(middle), Some(*spot));
            for (_, other) in &spots[at + 1..] {
                let apart = area.bottom <= other.top || area.right <= other.left;
                assert!(apart, "{spot:?}");
            }
        }
        let mut view = View::default();
        for (spot, _) in &spots {
            view.step(false);
            assert_eq!(view.focus, Some(*spot));
        }
        view.step(false);
        assert_eq!(view.focus, Some(spots[0].0));
        view.step(true);
        assert_eq!(view.focus, Some(Spot::Close));
    }

    #[test]
    fn the_words_fit() {
        let fonts = Fonts::new();
        let wide = |area: &Area| area.right - area.left;
        for (spot, area) in View::spots() {
            if let Spot::Way(way) = spot {
                assert!(fonts.words(13.0).width(name(way)) < wide(&area) - 34.0);
            }
        }
        let theme = fonts.titles(13.0).width("Like the desktop");
        assert!(theme + 8.0 < (INNER + GAP) / 3.0 - GAP);
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn it_can_be_drawn_in_every_size() {
        let _turn = light::TURNS.lock().unwrap_or_else(|e| e.into_inner());
        let fonts = Fonts::new();
        for light in [false, true] {
            set_light(light);
            let view = View {
                light: Some(light),
                trouble: light.then(|| "This cannot be saved. No space left on device".into()),
                focus: Some(Spot::Way(HandOver::Click)),
                ..View::default()
            };
            for (width, height, scale) in [(460, 460, 1.0), (920, 920, 2.0), (1, 1, 1.0)] {
                let bytes = view.draw(&fonts, (width, height), scale).bytes();
                assert_eq!(bytes.len(), (width * height * 4) as usize);
                if let Some(folder) = std::env::var_os("FLOW_PICTURES").filter(|_| width == 920) {
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let name = if light { "settings-light" } else { "settings" };
                    let file = PathBuf::from(folder).join(format!("{name}.pam"));
                    std::fs::write(file, [header.as_bytes(), &bytes].concat()).unwrap();
                }
            }
        }
        set_light(false);
    }
}
