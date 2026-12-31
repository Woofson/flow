//! The window with the settings: a list of pages at the left, and all of a page beside it, as
//! in Remote and Brum. It is a program of its own, so that it can be open beside the picture
//! of a host. Every choice is saved at once. Names and addresses have a button for that.

use std::{
    error::Error,
    fs::TryLockError,
    io, iter, mem,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use flow_core::identity::Fingerprint;
use flow_draw::{
    canvas::{Area, Canvas, Fonts, Stroke},
    pen::{BACK, GEAR, Pen, shortened, under},
    surface::{self, Face, Pressed},
    theme::*,
};
use flow_proto::control::{VERSION, Version};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowAttributes, WindowId},
};

use crate::{
    about::{self, Facts, SOURCE},
    icons::{self, Icon},
    identity_in, light,
    machines::{self, Machine, Machines, NO_ADDRESS, label},
    new_identity,
    parts::{PARTS, Part},
    sessions,
    settings::{self, HandOver, TitleBar},
    size::{self, Choice},
    start::sentence,
    system,
    wants::{Want, choices},
};

const TITLE: &str = "Remote Client - Settings";
const WIDTH: f32 = 760.0;
const HEIGHT: f32 = 640.0;
const LINE: f32 = 20.0;
const GAP: f32 = 8.0;
/// The bar at the top.
const BAR: f32 = 42.0;
/// The list of pages, and a line of it.
const LIST: f32 = 190.0;
const ENTRY: f32 = 32.0;
/// Where the machines begin in the list, below their title.
const MACHINES: f32 = 190.0;
/// The page beside the list.
const LEFT: f32 = LIST + 20.0;
const INNER: f32 = WIDTH - 20.0 - LEFT;
const TOP: f32 = 56.0;
/// Where it says what went wrong, or what is done.
const MESSAGE: f32 = 594.0;
const MESSAGE_LEFT: f32 = LEFT + 100.0;
const WAYS: f32 = 156.0;
/// The second part of the page about the appearance.
const TITLE_BARS: f32 = 176.0;
/// The parts of the page of a machine.
const FIELDS: f32 = 88.0;
const ICONS: f32 = 152.0;
const WANTS: f32 = 218.0;
const NOTE: f32 = 520.0;
const KEY: f32 = 566.0;
/// The parts of the page about the program.
/// Large enough for the logo with the small squares, on every screen.
const LOGO: f32 = 128.0;
const BUTTONS: f32 = 200.0;
/// What the rest of the page shows: this computer, or what the program is made with.
const TABS: f32 = 244.0;
const COMPUTER: f32 = 284.0;
const HOSTS: f32 = 360.0;
/// The list of what the program is made with, and the text about one of them.
const PART: f32 = 24.0;
const PARTS_SHOWN: usize = 12;
const READ: f32 = COMPUTER + 34.0;
const READ_LINE: f32 = 18.0;
const READ_SHOWN: usize = 14;
/// Leaves room for the mark that shows which part of the text this is.
const READ_WIDTH: f32 = INNER - 14.0;
/// How many hosts there is room for.
const MOST_HOSTS: usize = 5;
/// Where the values begin, beside their names.
const VALUES: f32 = LEFT + 92.0;
const COPIED: &str = "Copied, without keys, addresses and names of computers";
/// Only here. Everywhere else, the author is Bolt J Woofson.
const AUTHOR: &str = "Author: Terje Tintin Tinnion";
const CONTACT: &str = "Contact: labs@boop.no";
const LICENCE: &str = "Free software under the AGPL-3.0, without warranty";
/// The buttons below the question whether to delete a machine.
const ANSWERS: f32 = 220.0;
/// The second half of a double click is not for the page that has just appeared.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

const HAND_OVER: &str = "Ctrl+Alt+Shift+Z or the pointer in the toolbar takes them back from the \
                         host. The host gets them again with:";
const BARS_NOTE: &str = "\"Always\" is for desktops without title bars. Machines and the settings \
                         get one then. The picture of a machine has the toolbar for that.";
const WANTS_NOTE: &str = "The highest bitrate counts at once, and the rest from the next \
                          connection. The toolbar can change the size at any time.";
const TOO_OLD: &str = "Highest bitrate: this machine needs a newer Remote Host for it";
const KEY_NOTE: &str = "Machines recognise this computer by its key. The part above is not \
                        secret. The secret part is in a file that only you can read. If somebody \
                        may have copied that file, for example from a backup, make a new key.";
const NEW_KEY: &str = "Make a new key? No machine knows this computer then, and you have to pair \
                       again with each of them. They stay in your list, with their settings.";
const OLD_KEY: &str = "The old key works until you remove this computer from the access list of \
                       each machine. Do that too if somebody may have copied it.";
const CONNECTED: &str = "Not while you are connected. Close the pictures of all machines first.";

/// Starts the program with the settings, at the page of this machine if there is one.
pub fn start(folder: &Path, machine: Option<Fingerprint>) -> io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["settings", "--settings"]).arg(folder);
    if let Some(key) = machine {
        command.args(["--machine", &key.to_string()]);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null());
    system::keep_apart(&mut command);
    command.spawn()
}

/// The settings window that belongs to the picture of a host, if it is open.
#[derive(Default)]
pub struct Opened {
    program: Option<Child>,
}

impl Opened {
    /// Opens it. A window that is open already may be behind something, so a new one takes its
    /// place. At most, that loses a name or an address that nobody has saved.
    pub fn open(&mut self, folder: &Path) -> io::Result<()> {
        self.close();
        self.program = Some(start(folder, None)?);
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Mouse,
    Look,
    /// This computer and its key.
    This,
    /// The program itself. It is at the bottom of the list, below the machines.
    About,
    Machine(Fingerprint),
}

/// The pages before those of the machines.
const PAGES: [Page; 3] = [Page::Mouse, Page::Look, Page::This];

/// What can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Page(Page),
    Way(HandOver),
    /// Light or not, or like the desktop.
    Theme(Option<bool>),
    TitleBar(TitleBar),
    Name,
    Address,
    /// Saves the name and the address.
    Save,
    /// Without one, the system decides about the icon.
    Icon(Option<Icon>),
    Want(Want),
    /// Asks whether to delete the machine.
    Delete,
    /// Deletes it.
    Really,
    /// Asks whether this computer should have a new key.
    NewKey,
    ReallyNew,
    /// Opens the page with the source code in the browser.
    Source,
    /// Copies the text for a report of a problem.
    Copy,
    /// Shows what the program is made with, or this computer.
    Tab(bool),
    /// Opens the licence of this part of the program.
    Part(usize),
    /// Back to the list of parts.
    Parts,
    Keep,
    /// Opens the page about the program.
    Logo,
    /// Closes the window. What was there before comes back.
    Back,
}

/// A machine, and what the user has typed about it. That stays while other pages are open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Edit {
    machine: Machine,
    name: String,
    address: String,
}

impl Edit {
    fn new(machine: Machine) -> Self {
        Self {
            name: machine.name.clone(),
            address: machines::short(machine.address),
            machine,
        }
    }

    fn is_changed(&self) -> bool {
        self.name.trim() != self.machine.name
            || machines::address(&self.address) != Some(self.machine.address)
    }
}

/// Everything that decides how the window looks.
#[derive(Default)]
struct View {
    page: Page,
    way: HandOver,
    /// What the user has picked: light or not, or like the desktop.
    light: Option<bool>,
    title_bar: TitleBar,
    /// The size of the screens of machines without a choice.
    usual: Choice,
    machines: Vec<Edit>,
    /// The first machine in the list, if there are too many for the window.
    first: usize,
    /// The key of this computer.
    key: String,
    facts: Facts,
    /// Whether "About" shows what the program is made with, and the first part that it shows.
    made_with: bool,
    first_part: usize,
    /// The part whose licence is open, with its lines and the first one that is shown.
    reading: Option<(usize, Vec<String>, usize)>,
    /// Whether the page asks if the machine should be deleted, or if the key should be new.
    asks: bool,
    /// Whether it is good, and what it says.
    message: Option<(bool, String)>,
    under_mouse: Option<Spot>,
    /// Reached with the keyboard. A field also gets what is typed.
    focus: Option<Spot>,
}

type Titles = Vec<(&'static str, (f32, f32))>;

/// The parts of the page of a machine: their titles with places, and their buttons.
fn wants_places() -> (Titles, Vec<(Want, Area)>) {
    const HIGH: f32 = 28.0;
    const BETWEEN: f32 = 6.0;
    let half = (INNER - 12.0) / 2.0;
    let places = [
        (LEFT, WANTS, INNER),
        (LEFT, WANTS + 128.0, half),
        (LEFT + half + 12.0, WANTS + 128.0, half),
        (LEFT, WANTS + 188.0, INNER),
        (LEFT, WANTS + 246.0, INNER),
    ];
    let (mut titles, mut buttons) = (Vec::new(), Vec::new());
    for ((title, columns, wants), (left, top, width)) in choices().into_iter().zip(places) {
        titles.push((title, (left, top)));
        let wide = (width + BETWEEN) / columns as f32;
        for (at, want) in wants.into_iter().enumerate() {
            let left = left + (at % columns) as f32 * wide;
            let top = top + 22.0 + (at / columns) as f32 * (HIGH + BETWEEN);
            buttons.push((want, Area::new(left, top, wide - BETWEEN, HIGH)));
        }
    }
    (titles, buttons)
}

/// How many machines the list shows at once.
fn room() -> usize {
    ((HEIGHT - 56.0 - MACHINES + 2.0) / (ENTRY + 2.0)) as usize
}

fn entry(at: usize, top: f32) -> Area {
    let top = top + at as f32 * (ENTRY + 2.0);
    Area::new(8.0, top, LIST - 16.0, ENTRY)
}

impl View {
    /// The machine of this page.
    fn edit(&self) -> Option<&Edit> {
        let Page::Machine(key) = self.page else {
            return None;
        };
        self.machines.iter().find(|edit| edit.machine.key == key)
    }

    fn edit_mut(&mut self) -> Option<&mut Edit> {
        let Page::Machine(key) = self.page else {
            return None;
        };
        let mut machines = self.machines.iter_mut();
        machines.find(|edit| edit.machine.key == key)
    }

    /// Takes over what is on the list now, but not over what the user is typing.
    fn update(&mut self, mut all: Vec<Machine>) {
        all.sort_by_key(|machine| label(machine).to_lowercase());
        let old = mem::take(&mut self.machines);
        let with_typed = |machine: Machine| {
            let typed = old.iter().find(|edit| edit.machine.key == machine.key);
            let typed = typed.filter(|edit| edit.is_changed()).map(|edit| Edit {
                machine: machine.clone(),
                ..edit.clone()
            });
            let typed = typed.filter(Edit::is_changed);
            typed.unwrap_or_else(|| Edit::new(machine))
        };
        self.machines = all.into_iter().map(with_typed).collect();
        self.first = self.first.min(self.machines.len().saturating_sub(room()));
        if self.edit().is_none() && matches!(self.page, Page::Machine(_)) {
            self.turn(Page::Mouse);
        }
    }

    fn turn(&mut self, page: Page) {
        self.page = page;
        self.asks = false;
        self.message = None;
        self.made_with = false;
        self.first_part = 0;
        self.reading = None;
        self.reveal(page);
    }

    /// Moves the list so far that it shows this page.
    fn reveal(&mut self, page: Page) {
        let place = |edit: &Edit| page == Page::Machine(edit.machine.key);
        if let Some(at) = self.machines.iter().position(place) {
            self.first = self.first.clamp((at + 1).saturating_sub(room()), at);
        }
    }

    fn scroll(&mut self, down: bool) {
        let last = self.machines.len().saturating_sub(room());
        self.first = match down {
            true => (self.first + 1).min(last),
            false => self.first.saturating_sub(1),
        };
    }

    /// Moves the text or the list of "About" by so many lines.
    fn roll(&mut self, by: isize) {
        let (first, all, shown) = match &mut self.reading {
            Some((_, lines, first)) => (first, lines.len(), READ_SHOWN),
            None => (&mut self.first_part, PARTS.len(), PARTS_SHOWN),
        };
        *first = first
            .saturating_add_signed(by)
            .min(all.saturating_sub(shown));
        // Enter must not open something that the list does not show any more.
        if let Some(Spot::Part(at)) = self.focus {
            let last = self.first_part + PARTS_SHOWN - 1;
            self.focus = Some(Spot::Part(at.clamp(self.first_part, last)));
        }
    }

    /// Opens the licence of a part.
    fn read(&mut self, at: usize, fonts: &Fonts) {
        if let Some(part) = PARTS.get(at) {
            self.message = None;
            self.reading = Some((at, part.read(fonts.words(12.0), READ_WIDTH), 0));
        }
    }

    /// The part of "About" below the buttons.
    fn about_spots(&self) -> Vec<(Spot, Area)> {
        let mut spots = vec![
            (Spot::Tab(false), Area::new(LEFT, TABS, 120.0, 28.0)),
            (Spot::Tab(true), Area::new(LEFT + 128.0, TABS, 150.0, 28.0)),
        ];
        if self.reading.is_some() {
            spots.push((Spot::Parts, Area::new(LEFT, COMPUTER, INNER, 28.0)));
        } else if self.made_with {
            let shown = (self.first_part..PARTS.len()).take(PARTS_SHOWN);
            spots.extend(shown.enumerate().map(|(line, at)| {
                let top = COMPUTER + line as f32 * PART;
                (Spot::Part(at), Area::new(LEFT, top, INNER - 10.0, PART))
            }));
        }
        spots
    }

    /// In units of the design, in the order of the keyboard.
    fn spots(&self) -> Vec<(Spot, Area)> {
        let pages = PAGES.into_iter().enumerate();
        let mut spots: Vec<_> = pages
            .map(|(at, page)| (Spot::Page(page), entry(at, BAR + 10.0)))
            .collect();
        let shown = self.machines.iter().skip(self.first).take(room());
        spots.extend(shown.enumerate().map(|(at, edit)| {
            let page = Page::Machine(edit.machine.key);
            (Spot::Page(page), entry(at, MACHINES))
        }));
        let bottom = Area::new(8.0, HEIGHT - 40.0, LIST - 16.0, ENTRY);
        spots.push((Spot::Page(Page::About), bottom));
        match self.page {
            Page::Mouse => {
                for (at, way) in HandOver::ALL.into_iter().enumerate() {
                    let area = Area::new(LEFT, WAYS + at as f32 * 30.0, INNER, 28.0);
                    spots.push((Spot::Way(way), area));
                }
            }
            Page::Look => {
                let wide = (INNER + GAP) / 3.0;
                for (at, light) in [None, Some(true), Some(false)].into_iter().enumerate() {
                    let left = LEFT + at as f32 * wide;
                    let area = Area::new(left, FIELDS + 24.0, wide - GAP, 36.0);
                    spots.push((Spot::Theme(light), area));
                }
                let bars = TitleBar::ALL.into_iter().filter(|_| system::TITLE_BARS);
                for (at, bar) in bars.enumerate() {
                    let left = LEFT + at as f32 * wide;
                    let area = Area::new(left, TITLE_BARS + 24.0, wide - GAP, 36.0);
                    spots.push((Spot::TitleBar(bar), area));
                }
            }
            Page::About => {
                spots.extend([
                    (Spot::Source, Area::new(LEFT, BUTTONS, 120.0, 32.0)),
                    (Spot::Copy, Area::new(LEFT + 128.0, BUTTONS, 150.0, 32.0)),
                ]);
                spots.extend(self.about_spots());
            }
            Page::This if self.asks => spots.extend([
                (Spot::ReallyNew, Area::new(LEFT, ANSWERS, 84.0, 32.0)),
                (Spot::Keep, Area::new(LEFT + 92.0, ANSWERS, 84.0, 32.0)),
            ]),
            Page::This => spots.push((Spot::NewKey, Area::new(LEFT, ANSWERS, 120.0, 32.0))),
            Page::Machine(_) if self.asks => spots.extend([
                (Spot::Really, Area::new(LEFT, ANSWERS, 84.0, 32.0)),
                (Spot::Keep, Area::new(LEFT + 92.0, ANSWERS, 84.0, 32.0)),
            ]),
            Page::Machine(_) => {
                let (top, wide) = (FIELDS + LINE, (INNER - 84.0 - 2.0 * GAP) / 2.0);
                spots.extend([
                    (Spot::Name, Area::new(LEFT, top, wide, 34.0)),
                    (Spot::Address, Area::new(LEFT + wide + GAP, top, wide, 34.0)),
                    (Spot::Save, Area::new(WIDTH - 104.0, top, 84.0, 34.0)),
                ]);
                let icons = Icon::ALL.into_iter().map(Some);
                let wide = (INNER + GAP) / (icons.len() + 1) as f32;
                for (at, icon) in iter::once(None).chain(icons).enumerate() {
                    let left = LEFT + at as f32 * wide;
                    let area = Area::new(left, ICONS + 22.0, wide - GAP, 34.0);
                    spots.push((Spot::Icon(icon), area));
                }
                let wants = wants_places().1.into_iter();
                let wants = wants.filter(|(want, _)| self.can(*want));
                spots.extend(wants.map(|(want, area)| (Spot::Want(want), area)));
                spots.push((Spot::Delete, Area::new(LEFT, 598.0, 84.0, 32.0)));
            }
        }
        spots.push((Spot::Logo, Area::new(42.0, 5.0, 108.0, 32.0)));
        spots.push((Spot::Back, Area::new(8.0, 7.0, 28.0, 28.0)));
        spots
    }

    /// Whether the machine of this page can do that, as far as we know.
    fn can(&self, want: Want) -> bool {
        let limits = self.edit().and_then(|edit| edit.machine.limits);
        !matches!(want, Want::Most(_)) || limits != Some(false)
    }

    fn at(&self, (x, y): (f32, f32)) -> Option<Spot> {
        let inside = |a: &Area| (a.left..a.right).contains(&x) && (a.top..a.bottom).contains(&y);
        let found = self.spots().into_iter().find(|(_, area)| inside(area));
        found.map(|(spot, _)| spot)
    }

    /// What the keyboard reaches next. The list moves along.
    fn step(&mut self, back: bool) {
        let is_page = |spot: &Spot| matches!(spot, Spot::Page(_));
        let machines = self.machines.iter().map(|edit| edit.machine.key);
        let pages = PAGES.into_iter();
        let pages = pages.chain(machines.map(Page::Machine));
        let pages = pages.chain([Page::About]).map(Spot::Page);
        let others = self.spots().into_iter().map(|(spot, _)| spot);
        let is_part = |spot: &Spot| matches!(spot, Spot::Part(_));
        let others = others.filter(|spot| !is_page(spot) && !is_part(spot));
        let mut spots: Vec<_> = pages.chain(others).collect();
        // Also the parts that the list does not show now.
        if self.made_with && self.reading.is_none() {
            let after = spots.iter().position(|spot| *spot == Spot::Tab(true));
            let after = after.map_or(spots.len(), |at| at + 1);
            spots.splice(after..after, (0..PARTS.len()).map(Spot::Part));
        }
        let now = spots.iter().position(|spot| Some(*spot) == self.focus);
        let next = match (now, back) {
            // The page is what matters, and the list comes before it.
            (None, false) => spots.iter().position(|spot| !is_page(spot)).unwrap_or(0),
            (None, true) => spots.len() - 1,
            (Some(at), false) => (at + 1) % spots.len(),
            (Some(at), true) => (at + spots.len() - 1) % spots.len(),
        };
        self.focus = spots.get(next).copied();
        if let Some(Spot::Page(page)) = self.focus {
            self.reveal(page);
        }
        if let Some(Spot::Part(at)) = self.focus {
            let first = (at + 1).saturating_sub(PARTS_SHOWN);
            self.first_part = self.first_part.clamp(first, at);
        }
    }

    fn typed(&mut self, letter: char) {
        let focus = self.focus;
        match (self.edit_mut(), focus) {
            (Some(edit), Some(Spot::Name)) => machines::type_name(&mut edit.name, letter),
            (Some(edit), Some(Spot::Address)) => {
                machines::type_address(&mut edit.address, letter);
            }
            _ => {}
        }
    }

    fn erase(&mut self, all: bool) {
        let focus = self.focus;
        let field = match (self.edit_mut(), focus) {
            (Some(edit), Some(Spot::Name)) => &mut edit.name,
            (Some(edit), Some(Spot::Address)) => &mut edit.address,
            _ => return,
        };
        if all {
            field.clear();
        } else {
            field.pop();
        }
    }

    fn draw(&self, fonts: &Fonts, size: (u32, u32), scale: f32) -> Canvas {
        let mut pen = Pen::new(fonts, size, (WIDTH, HEIGHT), scale);
        self.draw_frame(&mut pen);
        match self.page {
            Page::Mouse => {
                draw_title(&mut pen, "Mouse and keyboard");
                pen.paragraph(HAND_OVER, (LEFT, FIELDS), INNER, theme().muted);
            }
            Page::Look => {
                draw_title(&mut pen, "Appearance");
                let words = fonts.words(13.0 * scale);
                pen.write(words, "Theme", (LEFT, FIELDS), LINE, theme().text);
                if system::TITLE_BARS {
                    let place = (LEFT, TITLE_BARS);
                    pen.write(words, "Title bar", place, LINE, theme().text);
                    let place = (LEFT, TITLE_BARS + 70.0);
                    pen.paragraph(BARS_NOTE, place, INNER, theme().muted);
                }
            }
            Page::This => {
                draw_title(&mut pen, "This computer");
                if self.asks {
                    let top = pen.paragraph(NEW_KEY, (LEFT, FIELDS), INNER, theme().text);
                    pen.paragraph(OLD_KEY, (LEFT, top), INNER, theme().muted);
                } else {
                    let words = fonts.words(13.0 * scale);
                    pen.write(words, "Key", (LEFT, FIELDS), LINE, theme().text);
                    let numbers = fonts.numbers(12.0 * scale);
                    let place = (LEFT + 34.0, FIELDS);
                    pen.write(numbers, &self.key, place, LINE, theme().muted);
                    let place = (LEFT, FIELDS + 32.0);
                    pen.paragraph(KEY_NOTE, place, INNER, theme().muted);
                }
            }
            Page::About => {
                draw_about(&mut pen);
                match &self.reading {
                    Some((_, lines, first)) => draw_text(&mut pen, lines, *first),
                    None if self.made_with => {
                        let height = PARTS_SHOWN as f32 * PART;
                        let shown = (self.first_part, PARTS_SHOWN, PARTS.len());
                        draw_mark(&mut pen, WIDTH - 23.0, (COMPUTER, height), shown);
                    }
                    None => draw_facts(&mut pen, &self.facts),
                }
            }
            Page::Machine(_) => {
                if let Some(edit) = self.edit() {
                    draw_title(&mut pen, &label(&edit.machine));
                    if self.asks {
                        let [gone, stays] = question(&edit.machine, fonts);
                        let top = pen.paragraph(&gone, (LEFT, FIELDS), INNER, theme().text);
                        pen.paragraph(&stays, (LEFT, top), INNER, theme().muted);
                    } else {
                        draw_machine(&mut pen, &edit.machine);
                    }
                }
            }
        }
        for (spot, area) in self.spots() {
            self.draw_spot(&mut pen, spot, area);
            if self.focus == Some(spot) {
                pen.focus(area);
            }
        }
        if let Some((good, text)) = &self.message {
            let words = fonts.words(13.0 * scale);
            let room = (WIDTH - 20.0 - MESSAGE_LEFT) * scale;
            let colour = if *good { theme().green } else { theme().red };
            for (line, text) in words.wrap(text, room, 2).iter().enumerate() {
                let top = MESSAGE + line as f32 * LINE;
                pen.write(words, text, (MESSAGE_LEFT, top), LINE, colour);
            }
        }
        pen.canvas
    }

    /// The bar and the list, without what can be clicked.
    fn draw_frame(&self, pen: &mut Pen<'_>) {
        let (fonts, scale) = (pen.fonts, pen.scale);
        pen.fill(Area::new(0.0, 0.0, WIDTH, BAR), 0.0, theme().header);
        let list = Area::new(0.0, BAR, LIST, HEIGHT - BAR);
        pen.fill(list, 0.0, theme().panel);
        let line = Area::new(LIST - 1.0, BAR, 1.0, HEIGHT - BAR);
        pen.fill(line, 0.0, theme().border);
        let line = Area::new(0.0, BAR - 1.0, WIDTH, 1.0);
        pen.fill(line, 0.0, theme().border);
        let line = Area::new(0.0, HEIGHT - 48.0, LIST - 1.0, 1.0);
        pen.fill(line, 0.0, theme().border);
        let words = fonts.words(12.0 * scale);
        let title = match self.machines.len() {
            0 => "No machines yet",
            _ => "Machines",
        };
        let place = (17.0, MACHINES - 26.0);
        pen.write(words, title, place, LINE, theme().muted);
        // Which part of a long list this is.
        let height = room() as f32 * (ENTRY + 2.0) - 2.0;
        let shown = (self.first, room(), self.machines.len());
        draw_mark(pen, LIST - 6.0, (MACHINES, height), shown);
    }

    fn draw_spot(&self, pen: &mut Pen<'_>, spot: Spot, area: Area) {
        let (hot, focus) = (self.under_mouse == Some(spot), self.focus == Some(spot));
        let (fonts, scale) = (pen.fonts, pen.scale);
        match (spot, self.edit()) {
            (Spot::Page(page), _) => {
                let of = |key| self.machines.iter().find(|edit| edit.machine.key == key);
                let (icon, text): (&[Stroke], _) = match page {
                    Page::Mouse => (&GEAR, "Mouse and keyboard".into()),
                    Page::Look => (icons::SUN, "Appearance".into()),
                    Page::This => (icons::KEY, "This computer".into()),
                    Page::About => (icons::INFO, "About".into()),
                    Page::Machine(key) => match of(key) {
                        Some(edit) => (icons::of(&edit.machine), label(&edit.machine)),
                        None => return,
                    },
                };
                pen.entry(area, icon, &text, self.page == page, hot);
            }
            (Spot::Way(way), _) => pen.radio(area, name(way), self.way == way, hot),
            (Spot::Theme(light), _) => {
                let text = match light {
                    None => "Like the desktop",
                    Some(true) => "Light",
                    Some(false) => "Dark",
                };
                pen.choice(area, text, self.light == light, hot);
            }
            (Spot::TitleBar(bar), _) => {
                let text = match bar {
                    TitleBar::Desktop => "Like the desktop",
                    TitleBar::Always => "Always",
                    TitleBar::Never => "Never",
                };
                pen.choice(area, text, self.title_bar == bar, hot);
            }
            (Spot::Name, Some(edit)) => {
                pen.field(area, fonts.words(14.0 * scale), &edit.name, focus);
            }
            (Spot::Address, Some(edit)) => {
                pen.field(area, fonts.numbers(14.0 * scale), &edit.address, focus);
            }
            (Spot::Save, Some(edit)) => pen.button(area, "Save", edit.is_changed(), hot),
            (Spot::Icon(icon), Some(edit)) => {
                let on = edit.machine.icon == icon;
                pen.pick(area, icon.map_or(&[], Icon::strokes), on, hot);
                if icon.is_none() {
                    let words = fonts.words(13.0 * scale);
                    let left = (area.left + area.right - words.width("Auto") / scale) / 2.0;
                    let height = area.bottom - area.top;
                    pen.write(words, "Auto", (left, area.top), height, theme().text);
                }
            }
            (Spot::Want(want), Some(edit)) => {
                let on = want.is_on(&edit.machine.wants, self.usual);
                pen.choice(area, &want.text(), on, hot);
            }
            (Spot::Delete, _) => pen.button(area, "Delete", false, hot),
            (Spot::Really, _) => pen.button(area, "Delete", true, hot),
            (Spot::NewKey, _) => pen.button(area, "New key", false, hot),
            (Spot::ReallyNew, _) => pen.button(area, "New key", true, hot),
            (Spot::Keep, _) => pen.button(area, "Keep", false, hot),
            (Spot::Source, _) => pen.button(area, "Source code", false, hot),
            (Spot::Copy, _) => pen.button(area, "Copy for a report", false, hot),
            (Spot::Tab(parts), _) => {
                let text = if parts { "Made with" } else { "This computer" };
                pen.choice(area, text, self.made_with == parts, hot);
            }
            (Spot::Part(at), _) => {
                if hot {
                    pen.fill(area, 6.0, theme().active);
                }
                let Some(part) = PARTS.get(at) else {
                    return;
                };
                let words = fonts.words(13.0 * scale);
                let middle = (area.left + area.right) / 2.0;
                let room = (area.right - middle - 14.0) * scale;
                let name = shortened(words, &part.title(), room);
                let place = (area.left + 8.0, area.top);
                pen.write(words, &name, place, PART, theme().text);
                let licence = shortened(words, part.licence, room);
                pen.write(words, &licence, (middle, area.top), PART, theme().muted);
            }
            (Spot::Parts, _) => {
                if hot {
                    pen.fill(area, 6.0, theme().active);
                }
                let colour = if hot { theme().text } else { theme().muted };
                pen.strokes(&BACK, (area.left + 6.0, area.top + 6.0), 16.0, colour);
                let part = self.reading.as_ref().and_then(|(at, ..)| PARTS.get(*at));
                let titles = fonts.titles(13.0 * scale);
                let title = part.map(Part::title).unwrap_or_default();
                let title = shortened(titles, &title, (INNER - 40.0) * scale);
                let place = (area.left + 30.0, area.top);
                pen.write(titles, &title, place, 28.0, theme().text);
            }
            (Spot::Logo, _) => {
                if hot {
                    pen.fill(area, 6.0, theme().active);
                }
                let logo = pen.place(Area::new(46.0, 9.0, 24.0, 24.0));
                pen.canvas.logo(logo);
                let titles = fonts.titles(14.0 * scale);
                pen.write(titles, "Settings", (80.0, 0.0), BAR, theme().text);
            }
            (Spot::Back, _) => {
                if hot {
                    pen.fill(area, 6.0, theme().active);
                }
                let colour = if hot { theme().text } else { theme().muted };
                pen.strokes(&BACK, (area.left + 6.0, area.top + 6.0), 16.0, colour);
            }
            // Only machines have them.
            (Spot::Name | Spot::Address | Spot::Save | Spot::Icon(_) | Spot::Want(_), None) => {}
        }
    }
}

fn draw_title(pen: &mut Pen<'_>, text: &str) {
    let titles = pen.fonts.titles(16.0 * pen.scale);
    let text = shortened(titles, text, INNER * pen.scale);
    pen.write(titles, &text, (LEFT, TOP), 24.0, theme().text);
}

/// Which part of something long this is: the first one shown, how many are shown, and all.
fn draw_mark(
    pen: &mut Pen<'_>,
    left: f32,
    (top, height): (f32, f32),
    (first, shown, all): (usize, usize, usize),
) {
    if all > shown {
        let part = |count: usize| height * count as f32 / all as f32;
        // One that is too short cannot be seen.
        let long = part(shown).max(12.0);
        let top = top + (height - long) * first as f32 / (all - shown) as f32;
        pen.fill(Area::new(left, top, 3.0, long), 1.5, theme().border);
    }
}

/// The licence of a part of the program.
fn draw_text(pen: &mut Pen<'_>, lines: &[String], first: usize) {
    let words = pen.fonts.words(12.0 * pen.scale);
    for (at, line) in lines.iter().skip(first).take(READ_SHOWN).enumerate() {
        let place = (LEFT, READ + at as f32 * READ_LINE);
        pen.write(words, line, place, READ_LINE, theme().muted);
    }
    let height = READ_SHOWN as f32 * READ_LINE;
    let shown = (first, READ_SHOWN, lines.len());
    draw_mark(pen, WIDTH - 23.0, (READ, height), shown);
}

/// The top of the page about the program, without what can be clicked.
fn draw_about(pen: &mut Pen<'_>) {
    let logo = pen.place(Area::new(LEFT, TOP, LOGO, LOGO));
    pen.canvas.logo(logo);
    let left = LEFT + LOGO + 16.0;
    let titles = pen.fonts.titles(20.0 * pen.scale);
    let words = pen.fonts.words(13.0 * pen.scale);
    let name = (left, TOP + 6.0);
    pen.write(titles, "Remote Client", name, 28.0, theme().text);
    let version = about::version();
    let about = [&version, AUTHOR, CONTACT, LICENCE];
    for (at, text) in about.into_iter().enumerate() {
        let place = (left, TOP + 36.0 + at as f32 * LINE);
        pen.write(words, text, place, LINE, theme().muted);
    }
}

/// This computer and the hosts that it knows.
fn draw_facts(pen: &mut Pen<'_>, facts: &Facts) {
    let words = pen.fonts.words(13.0 * pen.scale);
    let mut line = |name: &str, value: &str, top: f32| {
        let scale = pen.scale;
        let room = |left: f32| (WIDTH - 20.0 - left) * scale;
        let name = shortened(words, name, room(LEFT) - room(VALUES) - 10.0 * scale);
        pen.write(words, &name, (LEFT, top), LINE, theme().muted);
        let value = shortened(words, value, room(VALUES));
        pen.write(words, &value, (VALUES, top), LINE, theme().text);
    };
    let Version { major, minor } = VERSION;
    let graphics = facts.graphics.as_deref();
    let graphics = graphics.unwrap_or("Known after the first connection");
    line("System", &facts.system, COMPUTER);
    line("Graphics", graphics, COMPUTER + LINE);
    line(
        "Protocol",
        &format!("{major}.{minor}"),
        COMPUTER + 2.0 * LINE,
    );
    for (at, (name, host)) in facts.hosts.iter().take(MOST_HOSTS).enumerate() {
        line(name, host, HOSTS + 24.0 + at as f32 * LINE);
    }
    let more = facts.hosts.len().saturating_sub(MOST_HOSTS);
    let more = match (facts.hosts.len(), more) {
        (0, _) => "Known after the first connection".into(),
        (_, 0) => String::new(),
        (_, more) => format!("and {more} more"),
    };
    let top = HOSTS + 24.0 + facts.hosts.len().min(MOST_HOSTS) as f32 * LINE;
    pen.write(words, &more, (LEFT, top), LINE, theme().muted);
    let titles = pen.fonts.titles(13.0 * pen.scale);
    pen.write(titles, "Hosts", (LEFT, HOSTS), LINE, theme().text);
}

/// The page of a machine, without what can be clicked.
fn draw_machine(pen: &mut Pen<'_>, machine: &Machine) {
    let words = pen.fonts.words(13.0 * pen.scale);
    let second = LEFT + (INNER - 84.0 - 2.0 * GAP) / 2.0 + GAP;
    let titles = [
        ("Name", (LEFT, FIELDS)),
        ("Address", (second, FIELDS)),
        ("Icon", (LEFT, ICONS)),
        ("Key", (LEFT, KEY)),
    ];
    let (mut parts, buttons) = wants_places();
    if machine.limits == Some(false) {
        // It is the last part. Its buttons are there, but do nothing.
        if let Some((_, place)) = parts.pop() {
            pen.write(words, TOO_OLD, place, LINE, theme().dim);
        }
        for (want, area) in buttons {
            if let Want::Most(_) = want {
                pen.faded(area, &want.text());
            }
        }
    }
    for (text, place) in titles.into_iter().chain(parts) {
        pen.write(words, text, place, LINE, theme().text);
    }
    pen.paragraph(WANTS_NOTE, (LEFT, NOTE), INNER, theme().muted);
    let numbers = pen.fonts.numbers(12.0 * pen.scale);
    let key = machine.key.to_string();
    pen.write(numbers, &key, (LEFT + 34.0, KEY), LINE, theme().muted);
}

/// What the user should know before a machine is gone.
fn question(machine: &Machine, fonts: &Fonts) -> [String; 2] {
    // A long name must not push the text over the buttons.
    let name = shortened(fonts.words(13.0), &label(machine), 160.0);
    [
        format!(
            "Delete {name}? This client forgets its name, its address, its key and its settings. \
             To use it again, you have to pair again."
        ),
        format!(
            "{name} still has this client on its own list. If it should not be able to connect \
             any more, remove it there too."
        ),
    ]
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
    /// When a click has asked something, got an answer or opened something.
    asked: Option<Instant>,
    error: Option<Box<dyn Error>>,
}

/// Opens a window with this room for its design, and with the title bar that the user wants.
pub fn open_window(
    events: &ActiveEventLoop,
    about: WindowAttributes,
    title: &str,
    (width, height): (f32, f32),
    folder: &Path,
) -> Result<Face, Box<dyn Error>> {
    let bar = settings::title_bar(folder);
    let ours = bar == TitleBar::Always;
    let height = if ours { height + surface::BAR } else { height };
    let about = about
        .with_title(title)
        .with_inner_size(LogicalSize::new(width, height))
        .with_decorations(bar == TitleBar::Desktop);
    let window = events.create_window(system::known_window(about))?;
    let face = Face::new(events, window)?;
    Ok(if ours { face.with_bar(title) } else { face })
}

/// Shows the settings until the user closes the window. Begins with this machine, if it is on
/// the list.
pub fn run(folder: PathBuf, machine: Option<Fingerprint>) -> Result<(), Box<dyn Error>> {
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
        asked: None,
        error: None,
    };
    app.load();
    let listed = |key: &Fingerprint| app.view.machines.iter().any(|e| e.machine.key == *key);
    if let Some(key) = machine.filter(listed) {
        app.view.turn(Page::Machine(key));
    }
    events.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

impl App {
    /// Another window can have changed something meanwhile.
    fn load(&mut self) {
        self.view.way = settings::hand_over(&self.folder);
        self.view.light = light::picked(&self.folder);
        self.view.title_bar = settings::title_bar(&self.folder);
        self.view.usual = size::usual(&self.folder);
        match identity_in(&self.folder) {
            Ok(own) => self.view.key = own.fingerprint().to_string(),
            Err(e) => self.complain(&format!("The key cannot be read. {e}")),
        }
        let all = self.machines().all();
        let known = all.as_deref().unwrap_or_default();
        self.view.facts = Facts::new(&self.folder, known);
        match all {
            Ok(all) => self.view.update(all),
            Err(e) => self.complain(&format!("The list of machines cannot be read. {e}")),
        }
    }

    fn dress(&mut self) {
        if let Some(screen) = &self.screen {
            self.desktop = light::dress(&screen.window, &self.folder);
        }
    }

    fn machines(&self) -> Machines {
        Machines::new(&self.folder)
    }

    fn complain(&mut self, text: &str) {
        self.view.message = Some((false, text.into()));
    }

    fn create(&mut self, events: &ActiveEventLoop) -> Result<(), Box<dyn Error>> {
        let about = Window::default_attributes().with_resizable(false);
        let screen = open_window(events, about, TITLE, (WIDTH, HEIGHT), &self.folder)?;
        screen.window.set_minimized(false);
        screen.window.focus_window();
        self.screen = Some(screen);
        self.dress();
        self.redraw();
        Ok(())
    }

    fn point(&mut self, mouse: (f64, f64)) {
        let screen = self.screen.as_mut();
        self.mouse = screen.map_or(mouse, |screen| screen.point(mouse));
    }

    fn under_mouse(&self) -> Option<Spot> {
        self.view.at(self.place()?)
    }

    /// Where the mouse is, in units of the design.
    fn place(&self) -> Option<(f32, f32)> {
        let screen = self.screen.as_ref()?;
        let room = (WIDTH, HEIGHT);
        Some(under(self.mouse, screen.size(), room, screen.scale()))
    }

    fn redraw(&mut self) {
        self.view.under_mouse = self.under_mouse();
        if let Some(screen) = &self.screen {
            screen.window.request_redraw();
            screen.window.set_cursor(match self.view.under_mouse {
                Some(Spot::Name | Spot::Address) => CursorIcon::Text,
                Some(_) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            });
        }
    }

    fn pick(&mut self, spot: Spot, events: &ActiveEventLoop) {
        let key = self.view.edit().map(|edit| edit.machine.key);
        let saved = match (spot, key, &self.screen) {
            (Spot::Back, ..) => return events.exit(),
            (Spot::Page(page), ..) => {
                self.view.turn(page);
                return self.redraw();
            }
            (Spot::Name | Spot::Address, ..) => {
                self.view.focus = Some(spot);
                return self.redraw();
            }
            (Spot::Logo, ..) => {
                self.view.turn(Page::About);
                return self.redraw();
            }
            (Spot::Source, ..) => {
                // A double click must not open it twice.
                self.asked = Some(Instant::now());
                self.view.message = None;
                if let Err(e) = system::open_link(SOURCE) {
                    self.complain(&format!("{SOURCE} cannot be opened. {e}"));
                }
                return self.redraw();
            }
            (Spot::Copy, _, Some(screen)) => {
                let copied = system::copy(&screen.window, &self.view.facts.report());
                self.view.message = Some(match copied {
                    Ok(()) => (true, COPIED.into()),
                    Err(e) => (
                        false,
                        format!("Nothing was copied. {}", sentence(&e.to_string())),
                    ),
                });
                return self.redraw();
            }
            (Spot::Tab(parts), ..) => {
                self.view.message = None;
                self.view.made_with = parts;
                self.view.reading = None;
                return self.redraw();
            }
            (Spot::Part(at), ..) => {
                self.view.read(at, &self.fonts);
                self.view.focus = self.view.focus.map(|_| Spot::Parts);
                // The second half of a double click would go back to the list.
                self.asked = Some(Instant::now());
                return self.redraw();
            }
            (Spot::Parts, ..) => {
                let part = self.view.reading.take().map(|(at, ..)| Spot::Part(at));
                self.view.focus = self.view.focus.and(part);
                self.asked = Some(Instant::now());
                return self.redraw();
            }
            (Spot::Save, ..) => {
                self.save();
                return self.redraw();
            }
            (Spot::ReallyNew, ..) => {
                self.new_key();
                return self.redraw();
            }
            (Spot::NewKey, ..) if self.is_connected() => {
                self.complain(CONNECTED);
                return self.redraw();
            }
            (Spot::Delete | Spot::NewKey | Spot::Keep, ..) => {
                self.view.asks = spot != Spot::Keep;
                self.view.message = None;
                // Enter must not delete anything by accident.
                let next = match (self.view.asks, self.view.page) {
                    (true, _) => Spot::Keep,
                    (false, Page::This) => Spot::NewKey,
                    (false, _) => Spot::Delete,
                };
                self.view.focus = self.view.focus.map(|_| next);
                self.asked = Some(Instant::now());
                return self.redraw();
            }
            (Spot::Really, Some(key), _) => {
                self.delete(key);
                return self.redraw();
            }
            (Spot::Way(way), ..) => settings::keep_hand_over(&self.folder, way).map_err(Into::into),
            (Spot::Theme(light), _, Some(screen)) => {
                light::choose(&screen.window, &self.folder, light, self.desktop).map_err(Into::into)
            }
            (Spot::TitleBar(bar), ..) => {
                let before = settings::title_bar(&self.folder);
                let saved = settings::keep_title_bar(&self.folder, bar);
                if saved.is_ok() && bar != before {
                    self.load();
                    // Only a new window has another title bar.
                    self.screen = None;
                    self.mouse = (-1.0, -1.0);
                    self.held = ModifiersState::empty();
                    if let Err(e) = self.create(events) {
                        self.error = Some(e);
                        events.exit();
                    }
                    return;
                }
                saved.map_err(Into::into)
            }
            (Spot::Icon(icon), Some(key), _) => self.machines().pick_icon(key, icon),
            (Spot::Want(want), Some(key), _) => {
                let saved = self.machines().prefer(key, |wants| want.choose(wants));
                saved.map(drop)
            }
            (Spot::Theme(_) | Spot::Copy | Spot::Icon(_) | Spot::Want(_) | Spot::Really, ..) => {
                Ok(())
            }
        };
        self.view.message = None;
        // Shows what counts, also if it was not saved.
        self.load();
        if let Err(e) = saved {
            self.complain(&format!(
                "This cannot be saved. {}",
                sentence(&e.to_string())
            ));
        }
        self.redraw();
    }

    /// Whether a picture is open anywhere.
    fn is_connected(&self) -> bool {
        let file = sessions(&self.folder);
        file.is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
    }

    fn new_key(&mut self) {
        self.asked = Some(Instant::now());
        self.view.asks = false;
        self.view.focus = None;
        // No picture can begin until this is dropped.
        let file = sessions(&self.folder);
        if let Ok(file) = &file
            && matches!(file.try_lock(), Err(TryLockError::WouldBlock))
        {
            return self.complain(CONNECTED);
        }
        match new_identity(&self.folder) {
            Ok(_) => {
                self.view.message =
                    Some((true, "The key is new. Pair with your machines again".into()));
                self.load();
            }
            Err(e) => self.complain(&format!("The old key stays. {}", sentence(&e.to_string()))),
        }
    }

    /// The name and the address of the machine.
    fn save(&mut self) {
        let Some(edit) = self.view.edit() else {
            return;
        };
        let (key, name) = (edit.machine.key, edit.name.trim().to_owned());
        if name.is_empty() {
            self.view.focus = Some(Spot::Name);
            return self.complain("The machine needs a name");
        }
        let Some(address) = machines::address(&edit.address) else {
            self.view.focus = Some(Spot::Address);
            return self.complain(NO_ADDRESS);
        };
        match self.machines().change(key, &name, address) {
            Ok(()) => {
                self.view.message = Some((true, "The name and the address are saved".into()));
                self.load();
                // The list is in the order of the names.
                self.view.reveal(Page::Machine(key));
            }
            Err(e) => self.complain(&sentence(&e.to_string())),
        }
    }

    fn delete(&mut self, key: Fingerprint) {
        let name = self.view.edit().map(|edit| label(&edit.machine));
        self.asked = Some(Instant::now());
        match self.machines().remove(key) {
            Ok(()) => {
                self.load();
                self.view.focus = None;
                let text = format!("{} is deleted", name.unwrap_or_default());
                self.view.message = Some((true, text));
            }
            Err(e) => self.complain(&sentence(&e.to_string())),
        }
    }

    fn key(&mut self, event: &KeyEvent, events: &ActiveEventLoop) {
        let typing = matches!(self.view.focus, Some(Spot::Name | Spot::Address));
        match &event.logical_key {
            Key::Named(NamedKey::Backspace) => self.view.erase(self.held.control_key()),
            Key::Named(key @ (NamedKey::ArrowDown | NamedKey::ArrowUp))
                if self.view.reading.is_some() =>
            {
                self.view
                    .roll(if *key == NamedKey::ArrowDown { 1 } else { -1 });
            }
            Key::Named(key @ (NamedKey::PageDown | NamedKey::PageUp)) if self.view.made_with => {
                let page = PARTS_SHOWN as isize;
                self.view.roll(if *key == NamedKey::PageDown {
                    page
                } else {
                    -page
                });
            }
            // Holding one of the others must not do it again and again.
            _ if event.repeat => return,
            Key::Named(NamedKey::Escape) if self.view.asks => {
                return self.pick(Spot::Keep, events);
            }
            Key::Named(NamedKey::Escape) if self.view.reading.is_some() => {
                return self.pick(Spot::Parts, events);
            }
            Key::Named(NamedKey::Escape) => return events.exit(),
            Key::Named(NamedKey::Tab) => self.view.step(self.held.shift_key()),
            Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => self.view.step(false),
            Key::Named(NamedKey::ArrowUp | NamedKey::ArrowLeft) => self.view.step(true),
            Key::Named(NamedKey::Enter) if typing => return self.pick(Spot::Save, events),
            Key::Named(NamedKey::Space) if typing => self.view.typed(' '),
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                if let Some(spot) = self.view.focus {
                    return self.pick(spot, events);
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

    fn window_event(&mut self, events: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        // Something may still come from a window that is gone.
        if self.screen.as_ref().is_none_or(|s| s.window.id() != id) {
            return;
        }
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
                self.dress();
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
                self.point((position.x, position.y));
                if self.under_mouse() != self.view.under_mouse {
                    self.redraw();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.point((-1.0, -1.0));
                self.redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // A touchpad says it much more often than a wheel.
                let (y, lines) = match delta {
                    MouseScrollDelta::LineDelta(_, y) => (f64::from(y), 3),
                    MouseScrollDelta::PixelDelta(by) => (by.y, 1),
                };
                match self.place() {
                    Some((x, _)) if y != 0.0 && x < LIST => self.view.scroll(y < 0.0),
                    Some(_) if y != 0.0 && self.view.made_with => {
                        self.view.roll(if y < 0.0 { lines } else { -lines });
                    }
                    _ => return,
                }
                self.redraw();
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                match self.screen.as_ref().and_then(Face::press) {
                    Some(Pressed::Close) => return events.exit(),
                    Some(Pressed::Moves) => return,
                    None => {}
                }
                if self.asked.is_some_and(|at| at.elapsed() < DOUBLE_CLICK) {
                    return;
                }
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
    use flow_core::identity::Identity;

    use super::*;
    use crate::machines::Wants;

    fn machine(name: &str) -> Machine {
        Machine {
            key: Identity::generate().unwrap().0.fingerprint(),
            address: "10.0.0.2:47600".parse().unwrap(),
            name: name.into(),
            used: None,
            system: None,
            icon: None,
            wants: Wants::default(),
            limits: None,
            protocol: None,
        }
    }

    fn view(names: &[&str]) -> View {
        let mut view = View::default();
        view.update(names.iter().map(|name| machine(name)).collect());
        view
    }

    /// The page of the first machine.
    fn at_machine(names: &[&str]) -> View {
        let mut view = view(names);
        view.turn(Page::Machine(view.machines[0].machine.key));
        view
    }

    fn many(count: usize) -> Vec<String> {
        (0..count).map(|n| format!("machine {n:02}")).collect()
    }

    #[test]
    fn everything_can_be_reached_and_nothing_overlaps() {
        let names = many(30);
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let look = View {
            page: Page::Look,
            ..View::default()
        };
        let mut asks = at_machine(&["tv"]);
        asks.asks = true;
        let this = |asks| View {
            page: Page::This,
            asks,
            ..View::default()
        };
        let mut old = at_machine(&["tv"]);
        old.machines[0].machine.limits = Some(false);
        let limit = |view: &View| {
            view.spots()
                .iter()
                .any(|(s, _)| matches!(s, Spot::Want(Want::Most(_))))
        };
        assert!(!limit(&old) && limit(&at_machine(&["tv"])));
        let machines = [at_machine(&["tv"]), at_machine(&names), asks, old];
        let about = View {
            page: Page::About,
            ..view(&names)
        };
        let pages = [view(&[]), look, this(false), this(true), about];
        for mut view in pages.into_iter().chain(machines) {
            let spots = view.spots();
            for (at, (spot, area)) in spots.iter().enumerate() {
                assert!(area.right <= WIDTH && area.bottom <= HEIGHT, "{spot:?}");
                let middle = (
                    (area.left + area.right) / 2.0,
                    (area.top + area.bottom) / 2.0,
                );
                assert_eq!(view.at(middle), Some(*spot));
                for (other, b) in &spots[at + 1..] {
                    let apart = area.bottom <= b.top
                        || b.bottom <= area.top
                        || area.right <= b.left
                        || b.right <= area.left;
                    assert!(apart, "{spot:?} {other:?}");
                }
            }
            // The keyboard reaches all of it, also the machines that are not in sight, and
            // then begins again.
            let all = spots.len() + view.machines.len().saturating_sub(room());
            view.step(false);
            assert!(!matches!(view.focus, Some(Spot::Page(_))));
            let first = view.focus;
            let mut reached = Vec::new();
            for _ in 0..all {
                assert!(!reached.contains(&view.focus));
                assert!(
                    view.spots()
                        .iter()
                        .any(|(spot, _)| Some(*spot) == view.focus)
                );
                reached.push(view.focus);
                view.step(false);
            }
            assert_eq!(view.focus, first);
            view.step(true);
            assert_eq!(view.focus, reached.last().copied().flatten());
        }
    }

    #[test]
    fn the_words_fit() {
        let fonts = Fonts::new();
        let view = at_machine(&["tv"]);
        let wide = |area: &Area| area.right - area.left;
        for (spot, area) in view.spots().iter().chain(&self::view(&[]).spots()) {
            match spot {
                Spot::Way(way) => {
                    assert!(fonts.words(13.0).width(name(*way)) < wide(area) - 34.0);
                }
                Spot::Want(want) => {
                    let text = fonts.titles(13.0).width(&want.text());
                    assert!(text <= wide(area) - 8.0, "{want:?}");
                    assert!(area.bottom <= NOTE);
                }
                Spot::Page(Page::Mouse) => {
                    let text = fonts.titles(12.0).width("Mouse and keyboard");
                    assert!(text <= wide(area) - 42.0);
                }
                _ => {}
            }
        }
        let theme = fonts.titles(13.0).width("Like the desktop");
        let beside = INNER - LOGO - 16.0;
        for text in [AUTHOR, CONTACT, LICENCE] {
            assert!(fonts.words(13.0).width(text) <= beside);
        }
        const { assert!(TOP + 36.0 + 4.0 * LINE <= BUTTONS && TOP + LOGO <= BUTTONS) };
        let logo = |size: usize| flow_core::logo::logo(size).unwrap();
        assert!(std::ptr::eq(logo(LOGO as usize), logo(1000)));
        let version = about::version();
        let version = version.trim_end_matches(", with changes").to_owned() + ", with changes";
        assert!(fonts.words(13.0).width(&version) <= beside, "{version}");
        assert!(fonts.words(13.0).width(COPIED) <= WIDTH - 20.0 - MESSAGE_LEFT);
        assert!(HOSTS + 24.0 + (MOST_HOSTS + 1) as f32 * LINE <= MESSAGE);
        const { assert!(COMPUTER + PARTS_SHOWN as f32 * PART <= MESSAGE) };
        const { assert!(READ + READ_SHOWN as f32 * READ_LINE <= MESSAGE) };
        assert!(theme + 8.0 < (INNER + GAP) / 3.0 - GAP);
        let lines = |text: &str| fonts.words(13.0).wrap(text, INNER, 99).len() as f32;
        assert!(FIELDS + lines(HAND_OVER) * LINE <= WAYS);
        assert!(TITLE_BARS + 70.0 + lines(BARS_NOTE) * LINE <= MESSAGE);
        assert!(NOTE + lines(WANTS_NOTE) * LINE <= KEY);
        assert!(fonts.numbers(12.0).width(&"0".repeat(64)) + 34.0 <= INNER);
        assert!(FIELDS + 32.0 + lines(KEY_NOTE) * LINE <= ANSWERS);
        assert!(FIELDS + (lines(NEW_KEY) + lines(OLD_KEY)) * LINE + 12.0 <= ANSWERS);
        for name in ["W".repeat(64), "WWWW ".repeat(12), String::new()] {
            let [gone, stays] = question(&machine(&name), &fonts);
            assert!(FIELDS + (lines(&gone) + lines(&stays)) * LINE + 12.0 <= ANSWERS);
        }
    }

    #[test]
    fn what_is_typed_stays_until_it_is_saved() {
        let mut view = at_machine(&["tv", "work"]);
        view.focus = Some(Spot::Name);
        " Bølgen\u{1b}\n".chars().for_each(|c| view.typed(c));
        view.focus = Some(Spot::Address);
        view.erase(true);
        "10.0.0.7 x".chars().for_each(|c| view.typed(c));
        let texts = |view: &View| {
            let edit = view.edit().unwrap();
            (edit.name.clone(), edit.address.clone(), edit.is_changed())
        };
        let typed = ("tv Bølgen".into(), "10.0.0.7".into(), true);
        assert_eq!(texts(&view), typed);
        // Another page, and another program that saves something.
        let all = |view: &View| -> Vec<_> {
            let machines = view.machines.iter();
            machines.map(|edit| edit.machine.clone()).collect()
        };
        let page = view.page;
        view.turn(Page::Look);
        let mut changed = all(&view);
        changed[0].used = Some(5);
        changed[1].name = "a new name".into();
        view.update(changed);
        view.turn(page);
        assert_eq!(texts(&view), typed);
        assert_eq!(view.machines[0].name, "a new name");
        assert!(!view.machines[0].is_changed());
        // Buttons take no letters.
        view.focus = Some(Spot::Delete);
        view.typed('a');
        view.erase(true);
        assert_eq!(texts(&view), typed);
        // Saved: there is nothing to keep any more.
        let mut saved = all(&view);
        saved[1].name = "tv Bølgen".into();
        saved[1].address = "10.0.0.7:47600".parse().unwrap();
        view.update(saved);
        assert!(!texts(&view).2);
        // Names and addresses have an end.
        for (spot, letter) in [(Spot::Name, 'ø'), (Spot::Address, '1')] {
            view.focus = Some(spot);
            (0..99).for_each(|_| view.typed(letter));
        }
        let (name, address, _) = texts(&view);
        assert!(name.len() <= 64 && address.len() <= 60);
        // The machine is gone.
        view.asks = true;
        view.update(Vec::new());
        assert_eq!((view.page, view.asks), (Page::Mouse, false));
    }

    #[test]
    fn a_long_list_moves() {
        let names = many(30);
        let mut view = view(&names.iter().map(String::as_str).collect::<Vec<_>>());
        (0..99).for_each(|_| view.scroll(true));
        assert_eq!(view.first, 30 - room());
        view.turn(Page::Machine(view.machines[0].machine.key));
        assert_eq!(view.first, 0);
        view.turn(Page::Machine(view.machines[29].machine.key));
        assert_eq!(view.first, 30 - room());
        view.update(vec![machine("one")]);
        assert_eq!(view.first, 0);
        view.scroll(true);
        assert_eq!(view.first, 0);
    }

    #[test]
    fn the_list_of_parts_moves_and_opens() {
        let fonts = Fonts::new();
        let mut view = view(&["tv"]);
        view.turn(Page::About);
        let parts = |view: &View| {
            let spots = view.spots().into_iter();
            let parts = spots.filter_map(|(spot, _)| match spot {
                Spot::Part(at) => Some(at),
                _ => None,
            });
            parts.collect::<Vec<_>>()
        };
        assert!(parts(&view).is_empty());
        view.made_with = true;
        assert_eq!(parts(&view), (0..PARTS_SHOWN).collect::<Vec<_>>());
        view.roll(isize::MAX);
        assert_eq!(parts(&view).last(), Some(&(PARTS.len() - 1)));
        view.roll(isize::MIN);
        assert_eq!(view.first_part, 0);
        view.focus = Some(Spot::Part(1));
        view.roll(5);
        assert_eq!(view.focus, Some(Spot::Part(5)));
        view.roll(-5);
        assert_eq!(view.focus, Some(Spot::Part(5)));
        // The keyboard reaches every one, and the list shows it.
        view.focus = Some(Spot::Tab(true));
        for at in 0..PARTS.len() {
            view.step(false);
            assert_eq!(view.focus, Some(Spot::Part(at)));
            assert!(parts(&view).contains(&at));
        }
        view.step(false);
        assert_eq!(view.focus, Some(Spot::Logo));
        view.step(true);
        assert_eq!(view.focus, Some(Spot::Part(PARTS.len() - 1)));
        // A licence is open: to its end, and not further.
        let first = view.first_part;
        for at in 0..PARTS.len() {
            view.read(at, &fonts);
            view.roll(isize::MAX);
            let (_, lines, shown) = view.reading.as_ref().unwrap();
            assert_eq!(*shown, lines.len().saturating_sub(READ_SHOWN));
        }
        assert!(parts(&view).is_empty());
        assert_eq!(view.first_part, first);
        view.read(PARTS.len(), &fonts);
        view.turn(Page::Mouse);
        assert!(view.reading.is_none() && !view.made_with);
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn it_can_be_drawn_in_every_size() {
        let _turn = light::TURNS.lock().unwrap_or_else(|e| e.into_inner());
        let fonts = Fonts::new();
        let mut look = view(&["VIGGEN"]);
        look.page = Page::Look;
        look.message = Some((
            false,
            "This cannot be saved. No space left on device".into(),
        ));
        let mut mouse = view(&[]);
        mouse.focus = Some(Spot::Way(HandOver::Click));
        let mut one = at_machine(&["hawk", "VIGGEN", &"W".repeat(64)]);
        one.focus = Some(Spot::Name);
        one.typed('2');
        one.message = Some((false, "This cannot be saved. ".repeat(20)));
        let mut asks = at_machine(&[&"W".repeat(64)]);
        asks.asks = true;
        asks.focus = Some(Spot::Keep);
        let names = many(30);
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let mut old = at_machine(&names);
        old.machines[0].machine.limits = Some(false);
        let about_page = |hosts: usize| {
            let host = |n| {
                (
                    format!("machine {n}"),
                    "Windows 11, protocol 0.11".to_owned(),
                )
            };
            let facts = Facts {
                system: "CachyOS Linux, kernel 7.2.1-2-cachyos, Hyprland".into(),
                graphics: Some("NVIDIA GeForce RTX 5090, decodes with vulkan".into()),
                hosts: (0..hosts).map(host).collect(),
            };
            View {
                page: Page::About,
                facts,
                message: Some((true, COPIED.into())),
                ..view(&["VIGGEN"])
            }
        };
        let made_with = |reading: Option<&str>| {
            let mut view = View {
                made_with: true,
                message: None,
                ..about_page(1)
            };
            if let Some(name) = reading {
                let at = PARTS.iter().position(|part| part.name == name);
                view.read(at.unwrap(), &fonts);
                view.roll(3);
            }
            view
        };
        let this = |asks| View {
            page: Page::This,
            key: "0123456789abcdef".repeat(4),
            asks,
            ..view(&["VIGGEN"])
        };
        let pages = [
            ("mouse", mouse),
            ("look", look),
            ("machine", one),
            ("delete", asks),
            ("many", old),
            ("key", this(false)),
            ("about", about_page(1)),
            ("about-many", about_page(9)),
            ("parts", made_with(None)),
            ("licence", made_with(Some("aws-lc-sys"))),
            ("new-key", this(true)),
        ];
        for (light, (name, view)) in [false, true]
            .into_iter()
            .flat_map(|light| pages.iter().map(move |page| (light, page)))
        {
            set_light(light);
            for (width, height, scale) in [(760, 640, 1.0), (1520, 1280, 2.0), (1, 1, 1.0)] {
                let bytes = view.draw(&fonts, (width, height), scale).bytes();
                assert_eq!(bytes.len(), (width * height * 4) as usize);
                if let Some(folder) = std::env::var_os("FLOW_PICTURES").filter(|_| width == 1520) {
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let light = if light { "-light" } else { "" };
                    let file = PathBuf::from(folder).join(format!("settings-{name}{light}.pam"));
                    std::fs::write(file, [header.as_bytes(), &bytes].concat()).unwrap();
                }
            }
        }
        set_light(false);
    }
}
