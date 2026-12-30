//! The access list: a window with the machines that may connect to this host. It is opened from the icon, and
//! runs in a program of its own, because only an administrator may change them on an installed
//! host. A host that runs reads the list by itself, and ends sessions that are not allowed any
//! more.

use std::{
    error::Error,
    mem::discriminant,
    time::{Duration, Instant},
};

use flow_core::rights::Rights;
use flow_draw::{
    canvas::{Area, Canvas, Fonts, Stroke},
    pen::{Pen, shortened, under},
    surface::Face,
    theme::*,
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowId},
};

use crate::{
    keys::{Client, Keys, is_name},
    system,
};

const TITLE: &str = "Access list";
const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 520.0;
const EDGE: f32 = 24.0;
const INNER: f32 = WIDTH - 2.0 * EDGE;
const LINE: f32 = 20.0;
/// Where the page begins, if there is no message above it.
const TOP: f32 = 72.0;
const ROW: f32 = 60.0;
const GAP: f32 = 8.0;
/// The second half of a double click is not for the page that has just appeared.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// The icon `monitor` of Lucide.
const SCREEN: [Stroke; 6] = [
    Stroke::Line([2.0, 3.0, 22.0, 3.0]),
    Stroke::Line([22.0, 3.0, 22.0, 17.0]),
    Stroke::Line([22.0, 17.0, 2.0, 17.0]),
    Stroke::Line([2.0, 17.0, 2.0, 3.0]),
    Stroke::Line([8.0, 21.0, 16.0, 21.0]),
    Stroke::Line([12.0, 17.0, 12.0, 21.0]),
];

/// What can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Client(usize),
    Name,
    Control,
    Clipboard,
    Save,
    /// Asks first, and does it on the page that asks.
    Remove,
    Back,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Page {
    List,
    /// With what the user has changed so far.
    Edit(Client),
    Remove(Client),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Message {
    good: bool,
    text: String,
}

/// Everything that decides how the window looks.
struct View {
    page: Page,
    clients: Vec<Client>,
    message: Option<Message>,
    /// The first client that is shown, if there are too many for the window.
    first: usize,
    under_mouse: Option<Spot>,
    /// Reached with the keyboard. The name also gets what is typed.
    focus: Option<Spot>,
}

impl View {
    fn message_lines(&self, fonts: &Fonts) -> Vec<String> {
        let text = self.message.as_ref().map(|m| m.text.as_str());
        let words = fonts.words(13.0);
        text.map_or_else(Vec::new, |text| words.wrap(text, INNER - 24.0, 4))
    }

    /// Where the page begins, below the message.
    fn top(&self, fonts: &Fonts) -> f32 {
        match self.message_lines(fonts).len() as f32 {
            0.0 => TOP,
            lines => TOP + lines * LINE + 28.0,
        }
    }

    /// How many clients fit into the window.
    fn room(&self, fonts: &Fonts) -> usize {
        ((HEIGHT - 20.0 - self.top(fonts) + GAP) / (ROW + GAP)) as usize
    }

    /// In units of the design, in the order of the keyboard.
    fn spots(&self, fonts: &Fonts) -> Vec<(Spot, Area)> {
        let top = self.top(fonts);
        let button = |right: f32| {
            let left = WIDTH - EDGE - right - 84.0;
            Area::new(left, HEIGHT - 52.0, 84.0, 32.0)
        };
        let tick = |at: f32| Area::new(EDGE - 6.0, top + at, INNER + 12.0, 28.0);
        match self.page {
            Page::List => (self.first..self.clients.len())
                .take(self.room(fonts))
                .enumerate()
                .map(|(line, client)| {
                    let top = top + line as f32 * (ROW + GAP);
                    (Spot::Client(client), Area::new(EDGE, top, INNER, ROW))
                })
                .collect(),
            Page::Edit(_) => vec![
                (Spot::Name, Area::new(EDGE, top + 24.0, INNER, 40.0)),
                (Spot::Control, tick(126.0)),
                (Spot::Clipboard, tick(156.0)),
                (Spot::Save, button(92.0)),
                (Spot::Back, button(0.0)),
                (Spot::Remove, button(INNER - 84.0)),
            ],
            Page::Remove(_) => vec![(Spot::Remove, button(92.0)), (Spot::Back, button(0.0))],
        }
    }

    fn at(&self, fonts: &Fonts, (x, y): (f32, f32)) -> Option<Spot> {
        let inside = |a: &Area| (a.left..a.right).contains(&x) && (a.top..a.bottom).contains(&y);
        let found = self.spots(fonts).into_iter().find(|(_, area)| inside(area));
        found.map(|(spot, _)| spot)
    }

    /// What the keyboard reaches next. The list moves along.
    fn step(&mut self, fonts: &Fonts, back: bool) {
        let spots: Vec<_> = if self.page == Page::List {
            (0..self.clients.len()).map(Spot::Client).collect()
        } else {
            self.spots(fonts)
                .into_iter()
                .map(|(spot, _)| spot)
                .collect()
        };
        if spots.is_empty() {
            return;
        }
        let now = self.focus.and_then(|f| spots.iter().position(|s| *s == f));
        let next = match (now, back) {
            (None, false) => 0,
            (None, true) => spots.len() - 1,
            (Some(at), false) => (at + 1) % spots.len(),
            (Some(at), true) => (at + spots.len() - 1) % spots.len(),
        };
        self.focus = spots.get(next).copied();
        if let Some(Spot::Client(client)) = self.focus {
            let room = self.room(fonts).max(1);
            self.first = self.first.clamp((client + 1).saturating_sub(room), client);
        }
    }

    fn scroll(&mut self, fonts: &Fonts, down: bool) {
        let last = self.clients.len().saturating_sub(self.room(fonts));
        let next = if down {
            self.first + 1
        } else {
            self.first.saturating_sub(1)
        };
        self.first = next.min(last);
    }

    /// The name, while the keyboard writes to it.
    fn field(&mut self) -> Option<&mut String> {
        match &mut self.page {
            Page::Edit(client) if self.focus == Some(Spot::Name) => Some(&mut client.name),
            _ => None,
        }
    }

    fn typed(&mut self, letter: char) {
        if let Some(name) = self.field() {
            name.push(letter);
            if !is_name(name) {
                name.pop();
            }
        }
    }

    fn draw(&self, fonts: &Fonts, size: (u32, u32), scale: f32) -> Canvas {
        let mut pen = Pen::new(fonts, size, (WIDTH, HEIGHT), scale);
        pen.header(
            EDGE,
            match self.page {
                Page::List => TITLE,
                Page::Edit(_) => "Change a machine",
                Page::Remove(_) => "Remove a machine",
            },
        );
        self.draw_message(&mut pen);
        let top = self.top(fonts);
        match &self.page {
            // There may be some that cannot be read, which the message says.
            Page::List if self.clients.is_empty() && self.message.is_none() => {
                let text = "No machine may connect yet. Pick \"Pair a new machine\" in the menu \
                            of the icon to let one in.";
                pen.paragraph(text, (EDGE, top), INNER, theme().muted);
            }
            Page::List => self.draw_more(&mut pen, top),
            Page::Edit(client) => draw_edit(&mut pen, client, top),
            Page::Remove(client) => {
                let text = removal(client, fonts);
                pen.paragraph(&text, (EDGE, top), INNER, theme().text);
            }
        }
        for (spot, area) in self.spots(fonts) {
            let (hot, focus) = (self.under_mouse == Some(spot), self.focus == Some(spot));
            match (spot, &self.page) {
                (Spot::Client(at), _) => {
                    if let Some(client) = self.clients.get(at) {
                        draw_client(&mut pen, area, client, hot);
                    }
                }
                (Spot::Name, Page::Edit(client)) => {
                    pen.field(area, fonts.words(15.0 * scale), &client.name, focus);
                }
                (Spot::Control, Page::Edit(client)) => {
                    pen.tick(
                        area,
                        "Use the mouse and keyboard",
                        client.rights.control,
                        hot,
                    );
                }
                (Spot::Clipboard, Page::Edit(client)) => {
                    pen.tick(area, "Copy and paste text", client.rights.clipboard, hot);
                }
                (Spot::Save, _) => pen.button(area, "Save", true, hot),
                (Spot::Remove, page) => {
                    pen.button(area, "Remove", matches!(page, Page::Remove(_)), hot);
                }
                (Spot::Back, _) => pen.button(area, "Back", false, hot),
                // No other page has them.
                (Spot::Name | Spot::Control | Spot::Clipboard, _) => {}
            }
            if focus {
                pen.focus(area);
            }
        }
        pen.canvas
    }

    fn draw_message(&self, pen: &mut Pen<'_>) {
        let Some(message) = &self.message else {
            return;
        };
        let lines = self.message_lines(pen.fonts);
        let area = Area::new(EDGE, TOP, INNER, lines.len() as f32 * LINE + 16.0);
        let edge = if message.good {
            theme().green
        } else {
            theme().red
        };
        pen.fill(area, 8.0, theme().panel);
        pen.border(area, 8.0, 1.0, edge);
        let words = pen.fonts.words(13.0 * pen.scale);
        for (line, text) in lines.iter().enumerate() {
            let top = TOP + 8.0 + line as f32 * LINE;
            pen.write(words, text, (EDGE + 12.0, top), LINE, theme().text);
        }
    }

    /// Shows which part of a long list this is.
    fn draw_more(&self, pen: &mut Pen<'_>, top: f32) {
        let (all, room) = (self.clients.len(), self.room(pen.fonts));
        if all <= room {
            return;
        }
        let height = HEIGHT - 20.0 - top;
        let part = |clients: usize| height * clients as f32 / all as f32;
        let bar = |top, height| Area::new(WIDTH - 14.0, top, 4.0, height);
        pen.fill(bar(top, height), 2.0, theme().panel);
        pen.fill(bar(top + part(self.first), part(room)), 2.0, theme().border);
    }
}

/// What to call a client, also if it has no name.
fn label(client: &Client) -> String {
    if client.name.is_empty() {
        let start: String = client.key.to_string().chars().take(8).collect();
        format!("Without a name, key {start}")
    } else {
        client.name.clone()
    }
}

fn may(rights: Rights) -> &'static str {
    match (rights.control, rights.clipboard) {
        (true, true) => "Mouse and keyboard, copy and paste",
        (true, false) => "Mouse and keyboard, no copy and paste",
        (false, true) => "Watching, copy and paste",
        (false, false) => "Only watching",
    }
}

fn removal(client: &Client, fonts: &Fonts) -> String {
    let name = shortened(fonts.words(13.0), &label(client), 160.0);
    format!(
        "{name} may not connect any more. If it is connected now, that ends at once. To let it \
         in again, you have to pair again."
    )
}

fn draw_client(pen: &mut Pen<'_>, area: Area, client: &Client, hot: bool) {
    let theme = theme();
    let (inside, edge) = if hot {
        (theme.active, theme.amber)
    } else {
        (theme.panel, theme.border)
    };
    pen.fill(area, 10.0, inside);
    pen.border(area, 10.0, 1.0, edge);
    pen.strokes(
        &SCREEN,
        (area.left + 16.0, area.top + 16.0),
        28.0,
        theme.amber,
    );
    let left = area.left + 60.0;
    let titles = pen.fonts.titles(15.0 * pen.scale);
    let name = shortened(
        titles,
        &label(client),
        (area.right - 16.0 - left) * pen.scale,
    );
    pen.write(titles, &name, (left, area.top + 9.0), 22.0, theme.text);
    let words = pen.fonts.words(12.0 * pen.scale);
    let place = (left, area.top + 31.0);
    pen.write(words, may(client.rights), place, 18.0, theme.muted);
}

fn draw_edit(pen: &mut Pen<'_>, client: &Client, top: f32) {
    let (words, theme) = (pen.fonts.words(13.0 * pen.scale), theme());
    for (text, at) in [("Name", 0.0), ("It may", 80.0), ("Key", 200.0)] {
        pen.write(words, text, (EDGE, top + at), LINE, theme.text);
    }
    let small = pen.fonts.words(12.0 * pen.scale);
    let always = "It can always see the screen and hear the sound.";
    pen.write(small, always, (EDGE, top + 100.0), LINE, theme.dim);
    let numbers = pen.fonts.numbers(12.0 * pen.scale);
    let key = client.key.to_string();
    let (first, second) = key.split_at(key.len() / 2);
    pen.write(numbers, first, (EDGE, top + 224.0), LINE, theme.muted);
    pen.write(numbers, second, (EDGE, top + 244.0), LINE, theme.muted);
    let text = "If it is connected, a change of what it may do ends that. It can connect again \
                at once.";
    // A long message above leaves no room for it.
    if top + 320.0 < HEIGHT - 52.0 {
        pen.paragraph(text, (EDGE, top + 280.0), INNER, theme.muted);
    }
}

struct App {
    keys: Keys,
    fonts: Fonts,
    view: View,
    screen: Option<Face>,
    mouse: (f64, f64),
    held: ModifiersState,
    /// When a click has opened another page.
    turned: Option<Instant>,
    error: Option<Box<dyn Error>>,
}

/// Shows the window until the user closes it.
pub fn run(keys: &Keys) -> Result<(), Box<dyn Error>> {
    let events = EventLoop::new()?;
    let mut app = App::new(keys);
    app.load();
    events.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

/// A reason as a sentence of its own.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

impl App {
    fn new(keys: &Keys) -> Self {
        Self {
            keys: keys.clone(),
            fonts: Fonts::new(),
            view: View {
                page: Page::List,
                clients: Vec::new(),
                message: None,
                first: 0,
                under_mouse: None,
                focus: None,
            },
            screen: None,
            mouse: (-1.0, -1.0),
            held: ModifiersState::empty(),
            turned: None,
            error: None,
        }
    }

    /// Reads the list, and keeps the place in it as far as that is there.
    fn load(&mut self) {
        match self.keys.clients() {
            Ok(mut clients) => {
                clients.sort_by_key(|client| label(client).to_lowercase());
                if self.view.clients != clients {
                    // Another one may be in that place now.
                    self.view.focus = None;
                }
                self.view.clients = clients;
                // It could not be read before.
                self.view.message.take_if(|message| !message.good);
            }
            Err(e) => {
                self.view.clients.clear();
                self.view.focus = None;
                self.complain(&format!("The list cannot be read. {e}"));
            }
        }
        let last = self.view.clients.len();
        let room = self.view.room(&self.fonts);
        self.view.first = self.view.first.min(last.saturating_sub(room));
    }

    fn complain(&mut self, text: &str) {
        self.view.message = Some(Message {
            good: false,
            text: text.into(),
        });
    }

    fn redraw(&mut self) {
        self.view.under_mouse = self.under_mouse();
        if let Some(screen) = &self.screen {
            screen.window.request_redraw();
            screen.window.set_cursor(match self.view.under_mouse {
                Some(Spot::Name) => CursorIcon::Text,
                Some(_) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            });
        }
    }

    fn under_mouse(&self) -> Option<Spot> {
        let screen = self.screen.as_ref()?;
        let place = under(self.mouse, screen.size(), (WIDTH, HEIGHT), screen.scale());
        self.view.at(&self.fonts, place)
    }

    fn turn(&mut self, page: Page, focus: Option<Spot>) {
        self.view.page = page;
        self.view.message = None;
        self.view.focus = focus;
    }

    fn back(&mut self) {
        self.turn(Page::List, None);
        self.load();
    }

    fn pick(&mut self, spot: Spot) {
        match (spot, &mut self.view.page) {
            (Spot::Client(at), _) => {
                if let Some(client) = self.view.clients.get(at).cloned() {
                    self.turn(Page::Edit(client), Some(Spot::Name));
                }
            }
            (Spot::Name, _) => self.view.focus = Some(spot),
            (Spot::Control, Page::Edit(client)) => client.rights.control ^= true,
            (Spot::Clipboard, Page::Edit(client)) => client.rights.clipboard ^= true,
            (Spot::Save, _) => self.save(),
            (Spot::Remove, Page::Edit(client)) => {
                // What is on the list counts, and not what was typed.
                let key = client.key;
                let listed = self.view.clients.iter().find(|c| c.key == key).cloned();
                if let Some(client) = listed {
                    // Enter must not remove anything by accident.
                    self.turn(Page::Remove(client), Some(Spot::Back));
                }
            }
            (Spot::Remove, Page::Remove(client)) => {
                let (key, name) = (client.key, label(client));
                let result = self.keys.forget(key).map(drop);
                self.done(result, &format!("{name} may not connect any more"));
            }
            (Spot::Back, _) => self.back(),
            (Spot::Control | Spot::Clipboard | Spot::Remove, _) => {}
        }
        self.redraw();
    }

    fn save(&mut self) {
        let Page::Edit(client) = &self.view.page else {
            return;
        };
        let (key, name, rights) = (client.key, client.name.trim().to_owned(), client.rights);
        // Only what the user has changed: the rest may be different on the list by now.
        let old = self.view.clients.iter().find(|c| c.key == key);
        let new_name = old.is_none_or(|c| c.name != name).then_some(&*name);
        let new_rights = old.is_none_or(|c| c.rights != rights).then_some(rights);
        let text = format!(
            "{} is saved",
            label(&Client {
                key,
                name: name.clone(),
                rights
            })
        );
        let result = self.keys.change(key, new_name, new_rights);
        self.done(result, &text);
    }

    /// Goes back to the list, if that worked.
    fn done(&mut self, result: Result<(), Box<dyn Error>>, text: &str) {
        if let Err(e) = result {
            return self.complain(&sentence(&e.to_string()));
        }
        self.back();
        // The list may be impossible to read, which matters more.
        self.view.message.get_or_insert(Message {
            good: true,
            text: text.into(),
        });
    }

    fn key(&mut self, event: &KeyEvent, events: &ActiveEventLoop) {
        let typing = self.view.field().is_some();
        match &event.logical_key {
            Key::Named(NamedKey::Backspace) => {
                let all = self.held.control_key();
                if let Some(name) = self.view.field() {
                    name.pop();
                    if all {
                        name.clear();
                    }
                }
            }
            // Holding one of the others must not do it again and again.
            _ if event.repeat => return,
            Key::Named(NamedKey::Tab) => self.view.step(&self.fonts, self.held.shift_key()),
            Key::Named(NamedKey::ArrowDown) => self.view.step(&self.fonts, false),
            Key::Named(NamedKey::ArrowUp) => self.view.step(&self.fonts, true),
            Key::Named(NamedKey::Escape) if self.view.page == Page::List => return events.exit(),
            Key::Named(NamedKey::Escape) => self.back(),
            Key::Named(NamedKey::Enter) if typing => self.save(),
            Key::Named(NamedKey::Space) if typing => self.view.typed(' '),
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                if let Some(spot) = self.view.focus {
                    return self.pick(spot);
                }
            }
            _ if self.held.control_key() || self.held.alt_key() => return,
            _ => {
                let text = event.text.as_ref().map_or("", |text| text.as_str());
                text.chars().for_each(|letter| self.view.typed(letter));
            }
        }
        self.redraw();
    }

    fn create(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let about = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
            .with_resizable(false);
        let window = events.create_window(system::known_window(about))?;
        set_light(system::is_light(&window));
        let screen = Face::new(events, window)?;
        // Windows starts programs of administrators behind others, or minimized.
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
            WindowEvent::Focused(true) => {
                // Somebody may have paired in the other window meanwhile.
                if self.view.page == Page::List {
                    self.load();
                    self.redraw();
                }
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
            WindowEvent::MouseWheel { delta, .. } if self.view.page == Page::List => {
                let y = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                    MouseScrollDelta::PixelDelta(by) => by.y,
                };
                if y != 0.0 {
                    self.view.scroll(&self.fonts, y < 0.0);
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
                    let page = discriminant(&self.view.page);
                    self.pick(spot);
                    if discriminant(&self.view.page) != page {
                        self.turned = Some(Instant::now());
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use flow_core::identity::Identity;

    use super::*;

    fn view(clients: usize) -> View {
        let client = |n: usize| Client {
            key: Identity::generate().unwrap().0.fingerprint(),
            name: match n {
                0 => "griffon".into(),
                1 => "W".repeat(64),
                2 => String::new(),
                _ => format!("machine {n}"),
            },
            rights: Rights {
                control: n.is_multiple_of(2),
                clipboard: n.is_multiple_of(3),
            },
        };
        View {
            page: Page::List,
            clients: (0..clients).map(client).collect(),
            message: None,
            first: 0,
            under_mouse: None,
            focus: None,
        }
    }

    #[test]
    fn every_client_can_be_reached() {
        let fonts = Fonts::new();
        let mut view = view(20);
        for client in (0..20).chain([0]) {
            view.step(&fonts, false);
            let spot = Spot::Client(client);
            assert_eq!(view.focus, Some(spot));
            let shown = view.spots(&fonts);
            let area = shown.iter().find(|(s, _)| *s == spot).unwrap().1;
            assert!(area.bottom <= HEIGHT);
            assert_eq!(
                view.at(&fonts, (area.left + 1.0, area.top + 1.0)),
                Some(spot)
            );
        }
        (0..99).for_each(|_| view.scroll(&fonts, true));
        assert_eq!(view.first + view.room(&fonts), 20);
        view.clients.clear();
        view.first = 0;
        view.focus = None;
        view.step(&fonts, true);
        assert_eq!(view.focus, None);
    }

    #[test]
    fn only_names_can_be_typed() {
        let mut view = view(1);
        let mut client = view.clients[0].clone();
        client.name.clear();
        view.page = Page::Edit(client);
        let name = |view: &View| match &view.page {
            Page::Edit(client) => client.name.clone(),
            _ => unreachable!(),
        };
        view.focus = Some(Spot::Control);
        view.typed('a');
        assert_eq!(name(&view), "");
        view.focus = Some(Spot::Name);
        "Bølgen\t\n\u{1b} 2".chars().for_each(|c| view.typed(c));
        assert_eq!(name(&view), "Bølgen 2");
        "ø".repeat(99).chars().for_each(|c| view.typed(c));
        assert!(is_name(&name(&view)));
    }

    #[test]
    fn saving_changes_only_what_the_user_changed() {
        let folder = std::env::temp_dir().join(format!("flow-access-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let keys = Keys::new(Some(folder.clone())).unwrap();
        let key = Identity::generate().unwrap().0.fingerprint();
        // Without a name.
        keys.approve(key, None, None).unwrap();
        let mut app = App::new(&keys);
        app.load();
        let listed = || {
            let client = keys.clients().unwrap().remove(0);
            (client.name, client.rights)
        };

        app.pick(Spot::Client(0));
        app.pick(Spot::Control);
        app.pick(Spot::Save);
        assert_eq!(app.view.page, Page::List);
        let copies = Rights {
            control: false,
            clipboard: true,
        };
        assert_eq!(listed(), (String::new(), copies));

        // Somebody takes more away while the user types a name.
        app.pick(Spot::Client(0));
        app.view.typed('x');
        keys.change(key, None, Some(Rights::WATCH)).unwrap();
        app.pick(Spot::Save);
        assert_eq!(listed(), ("x".into(), Rights::WATCH));

        // Somebody removes it meanwhile, and it stays away.
        app.pick(Spot::Client(0));
        app.view.typed('y');
        keys.forget(key).unwrap();
        app.pick(Spot::Save);
        assert!(app.view.message.as_ref().is_some_and(|m| !m.good));
        assert!(keys.clients().unwrap().is_empty());
        app.back();

        // A list that cannot be read is said, until it can be read.
        std::fs::write(folder.join("clients"), "nonsense\n").unwrap();
        app.load();
        assert!(app.view.message.as_ref().is_some_and(|m| !m.good));
        std::fs::write(folder.join("clients"), "").unwrap();
        app.load();
        assert_eq!(app.view.message, None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn every_page_can_be_drawn_in_every_size() {
        let fonts = Fonts::new();
        let mut pages =
            ["empty", "list", "long", "edit", "remove", "error"].map(|name| (name, view(0)));
        pages[1].1 = view(4);
        pages[2].1 = view(30);
        let clients = view(3).clients;
        pages[1].1.message = Some(Message {
            good: true,
            text: "griffon is saved".into(),
        });
        pages[3].1.page = Page::Edit(clients[0].clone());
        pages[3].1.focus = Some(Spot::Name);
        pages[4].1.page = Page::Remove(clients[1].clone());
        pages[4].1.focus = Some(Spot::Back);
        pages[5].1.page = Page::Edit(clients[0].clone());
        pages[5].1.message = Some(Message {
            good: false,
            text: "A long reason why that did not work. ".repeat(6),
        });
        for (name, view) in &pages {
            for (width, height, scale) in [
                (460, 520, 1.0),
                (920, 1040, 2.0),
                (1, 1, 1.0),
                (900, 300, 1.5),
            ] {
                let canvas = view.draw(&fonts, (width, height), scale);
                assert_eq!(canvas.bytes().len(), (width * height * 4) as usize);
                let folder = std::env::var_os("FLOW_PICTURES");
                if let Some(folder) = folder.filter(|_| width == 920) {
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let picture = [header.as_bytes(), &canvas.bytes()].concat();
                    let file = format!("clients-{name}.pam");
                    std::fs::write(std::path::Path::new(&folder).join(file), picture).unwrap();
                }
            }
        }
    }
}
