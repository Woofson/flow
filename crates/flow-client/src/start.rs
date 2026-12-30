//! The window with the machines. The picture of a host opens in a program of its own, which
//! says how it goes. Meanwhile, this window is away.

use std::{
    error::Error,
    io::{self, BufRead, BufReader, Read, Write},
    iter,
    mem::discriminant,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use flow_core::pairing::Code;
use flow_draw::{
    canvas::{Area, Canvas, Colour, Fonts, Letters, Stroke},
    pen::{Pen, under},
    surface::Face,
    theme::*,
};
use flow_proto::control::System;
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowId},
};

use crate::{
    icons::{self, Icon},
    light,
    machines::{self, Machine, Machines, today},
    meet, system,
};

const TITLE: &str = "Remote Client";
const WIDTH: f32 = 460.0;
const HEIGHT: f32 = 520.0;
const EDGE: f32 = 24.0;
const INNER: f32 = WIDTH - 2.0 * EDGE;
const LINE: f32 = 20.0;
/// Where the machines begin, if there is no message above them.
const TOP: f32 = 72.0;
const ROW: f32 = 60.0;
const GAP: f32 = 8.0;
/// The button beside a machine.
const MORE: f32 = 32.0;
/// "5 minutes ago" gets old.
const REFRESH: Duration = Duration::from_secs(30);
/// Longer lines are cut.
const LONGEST: u64 = 2000;
/// The second half of a double click is not for the page that has just appeared.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// As long as names can be.
const MAX_NAME: usize = 64;
/// The longest address is shorter than this.
const MAX_ADDRESS: usize = 60;

/// What the program with the picture says, one line each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    Connected,
    /// What runs on the machine.
    System(System),
    /// Another host is at the address of the machine.
    OtherKey,
    /// Why there is no connection, or no longer.
    Failed(String),
}

impl News {
    fn to_line(&self) -> String {
        // Some of it comes from the host.
        let clean = |text: &str| -> String {
            let clean = |c: char| if c.is_control() { ' ' } else { c };
            text.chars().map(clean).collect()
        };
        match self {
            Self::Connected => "connected".into(),
            Self::OtherKey => "other-key".into(),
            Self::System(System { kind, name }) => format!("system {kind} {}", clean(name)),
            Self::Failed(why) => format!("failed {}", clean(why)),
        }
    }

    fn from_line(line: &str) -> Option<Self> {
        match line.split_once(' ') {
            None if line == "connected" => Some(Self::Connected),
            None if line == "other-key" => Some(Self::OtherKey),
            Some(("failed", why)) => Some(Self::Failed(why.into())),
            Some(("system", text)) => {
                let (kind, name) = text.split_once(' ').unwrap_or((text, ""));
                let (kind, name) = (kind.parse().ok()?, name.into());
                Some(Self::System(System { kind, name }))
            }
            _ => None,
        }
    }
}

/// Tells the window with the machines. If that is gone, nobody has to know.
pub fn tell(news: &News) {
    let mut out = io::stdout();
    let _ = writeln!(out, "{}", news.to_line()).and_then(|()| out.flush());
}

/// Why a picture has ended, if the user did not want that.
enum End {
    OtherKey,
    Failed(String),
}

/// Runs the picture of a machine until its window is closed. Returns why it has ended, if
/// the user did not want that.
fn show(machine: &Machine, folder: &Path, heard: impl Fn(News)) -> Result<(), End> {
    let run = || -> io::Result<(Option<End>, bool)> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("connect")
            .arg(machine.address.to_string())
            .args(["--key", &machine.key.to_string(), "--from-list"])
            .arg("--settings")
            .arg(folder);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        system::keep_apart(&mut command);
        let mut program = command.spawn()?;
        let mut why = None;
        if let Some(output) = program.stdout.take() {
            let mut output = BufReader::new(output);
            loop {
                let mut line = Vec::new();
                if output.by_ref().take(LONGEST).read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                match News::from_line(String::from_utf8_lossy(&line).trim_end()) {
                    Some(news @ (News::Connected | News::System(_))) => heard(news),
                    Some(News::OtherKey) => why = Some(End::OtherKey),
                    // It comes after the other one, and says less.
                    Some(News::Failed(text)) => {
                        why.get_or_insert(End::Failed(text));
                    }
                    None => {}
                }
            }
        }
        Ok((why, program.wait()?.success()))
    };
    match run() {
        Ok((Some(why), _)) => Err(why),
        Ok((None, true)) => Ok(()),
        Ok((None, false)) => Err(End::Failed(
            "The window with the picture has stopped by itself".into(),
        )),
        Err(e) => Err(End::Failed(format!(
            "The window with the picture cannot be opened: {e}"
        ))),
    }
}

/// How long ago that was, for people.
fn ago(used: Option<u64>, now: u64) -> String {
    let Some(used) = used else {
        return "not used yet".into();
    };
    let minutes = now.saturating_sub(used) / 60;
    let (count, unit) = match minutes {
        0 => return "used just now".into(),
        1..60 => (minutes, "minute"),
        60..1440 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    let many = if count == 1 { "" } else { "s" };
    format!("used {count} {unit}{many} ago")
}

const NO_ADDRESS: &str = "Type the address that the other machine shows, such as 192.168.1.10";

/// What can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    /// Opens the page for pairing.
    Pair,
    Machine(usize),
    /// Opens the page of this machine.
    More(usize),
    Name,
    Address,
    Code,
    /// Lets the system decide about the icon.
    Auto,
    Icon(Icon),
    /// Switches between light and dark.
    Theme,
    /// The main button of a page.
    Go,
    /// Asks whether to delete the machine.
    Delete,
    Back,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Form {
    address: String,
    code: String,
    /// The host is being asked.
    busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Page {
    List,
    Pair(Form),
    Edit(Edit),
    /// Asks before it is gone.
    Delete(Machine),
    /// Another host is where this machine was.
    OtherKey(Machine),
}

/// What the user changes about a machine.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Edit {
    machine: Machine,
    name: String,
    address: String,
    icon: Option<Icon>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Message {
    good: bool,
    text: String,
}

/// Everything that decides how the window looks.
struct View {
    page: Page,
    machines: Vec<Machine>,
    message: Option<Message>,
    /// The first machine that is shown, if there are too many for the window.
    first: usize,
    under_mouse: Option<Spot>,
    /// Reached with the keyboard. On the page for pairing, it also gets what is typed.
    focus: Option<Spot>,
    now: u64,
}

impl View {
    fn message_lines(&self, fonts: &Fonts) -> Vec<String> {
        let text = self.message.as_ref().map(|m| m.text.as_str());
        let words = fonts.words(13.0);
        text.map_or_else(Vec::new, |text| words.wrap(text, INNER - 24.0, 4))
    }

    /// Where the page begins, below the message.
    fn top(&self, fonts: &Fonts) -> f32 {
        let lines = self.message_lines(fonts).len() as f32;
        if lines == 0.0 {
            TOP
        } else {
            TOP + lines * LINE + 16.0 + 12.0
        }
    }

    /// How many machines fit into the window.
    fn room(&self, fonts: &Fonts) -> usize {
        ((HEIGHT - 20.0 - self.top(fonts) + GAP) / (ROW + GAP)) as usize
    }

    /// In units of the design, in the order of the keyboard.
    fn spots(&self, fonts: &Fonts) -> Vec<(Spot, Area)> {
        let top = self.top(fonts);
        let button = |right: f32, top: f32, width: f32| {
            Area::new(WIDTH - EDGE - right - width, top, width, 32.0)
        };
        match &self.page {
            Page::List => {
                let shown = (self.first..self.machines.len()).take(self.room(fonts));
                let row = |(line, machine): (usize, usize)| {
                    let top = top + line as f32 * (ROW + GAP);
                    let card = Area::new(EDGE, top, INNER - MORE - GAP, ROW);
                    let more = Area::new(WIDTH - EDGE - MORE, top, MORE, ROW);
                    [(Spot::Machine(machine), card), (Spot::More(machine), more)]
                };
                let mut spots: Vec<_> = shown.enumerate().flat_map(row).collect();
                spots.push((Spot::Theme, button(92.0, 20.0, 32.0)));
                spots.push((Spot::Pair, button(0.0, 20.0, 84.0)));
                spots
            }
            Page::Pair(form) => {
                let back = (Spot::Back, button(0.0, HEIGHT - 52.0, 84.0));
                if form.busy {
                    return vec![back];
                }
                vec![
                    (Spot::Address, Area::new(EDGE, top + 118.0, INNER, 40.0)),
                    (Spot::Code, Area::new(EDGE, top + 198.0, INNER, 56.0)),
                    (Spot::Go, button(92.0, HEIGHT - 52.0, 84.0)),
                    back,
                ]
            }
            Page::Edit(_) => {
                let mut spots = vec![
                    (Spot::Name, Area::new(EDGE, top + 24.0, INNER, 40.0)),
                    (Spot::Address, Area::new(EDGE, top + 104.0, INNER, 40.0)),
                ];
                let icons = Icon::ALL.into_iter().map(Spot::Icon);
                let wide = (INNER + GAP) / (icons.len() + 1) as f32;
                for (at, spot) in iter::once(Spot::Auto).chain(icons).enumerate() {
                    let left = EDGE + at as f32 * wide;
                    spots.push((spot, Area::new(left, top + 262.0, wide - GAP, 40.0)));
                }
                spots.extend([
                    (Spot::Go, button(92.0, HEIGHT - 52.0, 84.0)),
                    (Spot::Back, button(0.0, HEIGHT - 52.0, 84.0)),
                    (Spot::Delete, Area::new(EDGE, HEIGHT - 52.0, 84.0, 32.0)),
                ]);
                spots
            }
            Page::Delete(_) | Page::OtherKey(_) => vec![
                (Spot::Go, button(92.0, HEIGHT - 52.0, 100.0)),
                (Spot::Back, button(0.0, HEIGHT - 52.0, 84.0)),
            ],
        }
    }

    fn at(&self, fonts: &Fonts, (x, y): (f32, f32)) -> Option<Spot> {
        let inside = |a: &Area| (a.left..a.right).contains(&x) && (a.top..a.bottom).contains(&y);
        let found = self.spots(fonts).into_iter().find(|(_, area)| inside(area));
        found.map(|(spot, _)| spot)
    }

    /// What the keyboard reaches next. The list moves along. The arrow keys leave out what
    /// is beside the machines and the main button.
    fn step(&mut self, fonts: &Fonts, back: bool, arrow: bool) {
        let mut spots = Vec::new();
        if self.page == Page::List {
            for machine in 0..self.machines.len() {
                spots.push(Spot::Machine(machine));
                if !arrow || self.focus == Some(Spot::More(machine)) {
                    spots.push(Spot::More(machine));
                }
            }
        }
        let others = self.spots(fonts).into_iter().map(|(spot, _)| spot);
        spots.extend(others.filter(|spot| match spot {
            Spot::Machine(_) | Spot::More(_) => false,
            Spot::Theme => !arrow,
            _ => true,
        }));
        let now = self.focus.and_then(|f| spots.iter().position(|s| *s == f));
        let next = match (now, back) {
            (None, false) => 0,
            (None, true) => spots.len() - 1,
            (Some(at), false) => (at + 1) % spots.len(),
            (Some(at), true) => (at + spots.len() - 1) % spots.len(),
        };
        self.focus = spots.get(next).copied();
        if let Some(Spot::Machine(machine) | Spot::More(machine)) = self.focus {
            let room = self.room(fonts).max(1);
            self.first = self
                .first
                .clamp((machine + 1).saturating_sub(room), machine);
        }
    }

    fn scroll(&mut self, fonts: &Fonts, down: bool) {
        let last = self.machines.len().saturating_sub(self.room(fonts));
        let next = if down {
            self.first + 1
        } else {
            self.first.saturating_sub(1)
        };
        self.first = next.min(last);
    }

    /// The text that the keyboard writes to.
    fn field(&mut self) -> Option<&mut String> {
        match (&mut self.page, self.focus?) {
            (Page::Pair(form), _) if form.busy => None,
            (Page::Pair(form), Spot::Address) => Some(&mut form.address),
            (Page::Pair(form), Spot::Code) => Some(&mut form.code),
            (Page::Edit(edit), Spot::Name) => Some(&mut edit.name),
            (Page::Edit(edit), Spot::Address) => Some(&mut edit.address),
            _ => None,
        }
    }

    /// Adds a letter to the field with the keyboard, if it can be part of it.
    fn typed(&mut self, letter: char) {
        let (fits, most) = match self.focus {
            Some(Spot::Name) => (!letter.is_control(), MAX_NAME),
            Some(Spot::Address) => (
                letter.is_ascii_hexdigit() || ".:[]%".contains(letter),
                MAX_ADDRESS,
            ),
            Some(Spot::Code) => (letter.is_ascii_digit(), 6),
            _ => return,
        };
        let field = self.field();
        if let Some(field) = field.filter(|f| fits && f.len() + letter.len_utf8() <= most) {
            field.push(letter);
        }
    }

    fn erase(&mut self, all: bool) {
        match self.field() {
            Some(field) if all => field.clear(),
            Some(field) => drop(field.pop()),
            None => {}
        }
    }

    /// What was typed, or what is wrong with it, and where.
    fn filled(&self) -> Result<(SocketAddr, Code), (Spot, &'static str)> {
        let Page::Pair(form) = &self.page else {
            return Err((Spot::Pair, ""));
        };
        let address = machines::address(&form.address).ok_or((Spot::Address, NO_ADDRESS))?;
        let wrong = "The code has 6 digits";
        let code = form.code.parse().map_err(|_| (Spot::Code, wrong))?;
        Ok((address, code))
    }

    fn draw(&self, fonts: &Fonts, size: (u32, u32), scale: f32) -> Canvas {
        let mut pen = Pen::new(fonts, size, (WIDTH, HEIGHT), scale);
        let title = match self.page {
            Page::List => "Machines",
            Page::Pair(_) => "Pair a new machine",
            Page::Edit(_) => "Change a machine",
            Page::Delete(_) => "Delete a machine",
            Page::OtherKey(_) => "Another machine answered",
        };
        pen.header(EDGE, title);
        self.draw_message(&mut pen);
        let top = self.top(fonts);
        match &self.page {
            // There may be some that cannot be read, which the message says.
            Page::List if self.machines.is_empty() && self.message.is_none() => {
                draw_nothing(&mut pen, top);
            }
            Page::List => {}
            Page::Pair(form) => draw_form(&mut pen, form, top),
            Page::Edit(edit) => draw_edit(&mut pen, edit, top),
            Page::Delete(_) | Page::OtherKey(_) => {
                explain(&self.page, fonts)
                    .iter()
                    .fold(top, |top, (text, colour)| {
                        paragraph(&mut pen, text, top, *colour)
                    });
            }
        }
        for (spot, area) in self.spots(fonts) {
            let (hot, focus) = (self.under_mouse == Some(spot), self.focus == Some(spot));
            match (spot, &self.page) {
                (Spot::Machine(at), _) => {
                    if let Some(machine) = self.machines.get(at) {
                        draw_machine(&mut pen, area, machine, self.now, hot);
                    }
                }
                (Spot::Pair, _) => pen.button(area, "Pair", self.machines.is_empty(), hot),
                (Spot::Theme, _) => {
                    let icon = if is_light() { icons::MOON } else { icons::SUN };
                    draw_pick(&mut pen, area, icon, false, hot);
                }
                (Spot::Icon(icon), Page::Edit(edit)) => {
                    let on = edit.icon == Some(icon);
                    draw_pick(&mut pen, area, icon.strokes(), on, hot);
                }
                (Spot::Auto, Page::Edit(edit)) => {
                    draw_pick(&mut pen, area, &[], edit.icon.is_none(), hot);
                    let words = fonts.words(13.0 * scale);
                    let left = (area.left + area.right - words.width("Auto") / scale) / 2.0;
                    let height = area.bottom - area.top;
                    let colour = theme().text;
                    pen.write(words, "Auto", (left, area.top), height, colour);
                }
                (Spot::More(_), _) => draw_dots(&mut pen, area, hot),
                (Spot::Go, page) => {
                    let text = match page {
                        Page::Edit(_) => "Save",
                        Page::Delete(_) => "Delete",
                        Page::OtherKey(_) => "Pair again",
                        Page::List | Page::Pair(_) => "Pair",
                    };
                    pen.button(area, text, true, hot);
                }
                (Spot::Delete, _) => pen.button(area, "Delete", false, hot),
                (Spot::Name, Page::Edit(edit)) => {
                    let letters = fonts.words(15.0 * scale);
                    draw_field(&mut pen, area, letters, &edit.name, focus);
                }
                (Spot::Address, Page::Edit(edit)) => {
                    let letters = fonts.numbers(15.0 * scale);
                    draw_field(&mut pen, area, letters, &edit.address, focus);
                }
                (Spot::Back, _) => pen.button(area, "Back", false, hot),
                (Spot::Address, Page::Pair(form)) => {
                    let letters = fonts.numbers(15.0 * scale);
                    draw_field(&mut pen, area, letters, &form.address, focus);
                }
                (Spot::Code, Page::Pair(form)) => {
                    let letters = fonts.numbers(28.0 * scale);
                    draw_field(&mut pen, area, letters, &form.code, focus);
                }
                // No other page has them.
                (Spot::Name | Spot::Address | Spot::Code | Spot::Auto | Spot::Icon(_), _) => {}
            }
            if focus {
                pen.focus(area);
            }
        }
        self.draw_more(&mut pen, top);
        pen.canvas
    }

    fn draw_message(&self, pen: &mut Pen<'_>) {
        let Some(message) = &self.message else {
            return;
        };
        let lines = self.message_lines(pen.fonts);
        let area = Area::new(EDGE, TOP, INNER, lines.len() as f32 * LINE + 16.0);
        pen.fill(area, 8.0, theme().panel);
        pen.border(
            area,
            8.0,
            1.0,
            if message.good {
                theme().green
            } else {
                theme().red
            },
        );
        let words = pen.fonts.words(13.0 * pen.scale);
        for (line, text) in lines.iter().enumerate() {
            let top = TOP + 8.0 + line as f32 * LINE;
            pen.write(words, text, (EDGE + 12.0, top), LINE, theme().text);
        }
    }

    /// Shows which part of a long list this is.
    fn draw_more(&self, pen: &mut Pen<'_>, top: f32) {
        let (all, room) = (self.machines.len(), self.room(pen.fonts));
        if self.page != Page::List || all <= room {
            return;
        }
        let height = HEIGHT - 20.0 - top;
        let part = |machines: usize| height * machines as f32 / all as f32;
        let track = Area::new(WIDTH - 14.0, top, 4.0, height);
        pen.fill(track, 2.0, theme().panel);
        let shown = Area::new(WIDTH - 14.0, top + part(self.first), 4.0, part(room));
        pen.fill(shown, 2.0, theme().border);
    }
}

fn draw_nothing(pen: &mut Pen<'_>, top: f32) {
    let (titles, words) = (
        pen.fonts.titles(15.0 * pen.scale),
        pen.fonts.words(13.0 * pen.scale),
    );
    let lines = [
        (titles, "No machines yet", theme().text),
        (
            words,
            "Pick \"Pair a new machine\" in the menu of the icon of",
            theme().muted,
        ),
        (
            words,
            "Remote Host on the other machine. Then pick \"Pair\" here.",
            theme().muted,
        ),
    ];
    for (line, (letters, text, colour)) in lines.into_iter().enumerate() {
        let left = (WIDTH - letters.width(text) / pen.scale) / 2.0;
        let top = top + 130.0 + line as f32 * 24.0;
        pen.write(letters, text, (left, top), LINE, colour);
    }
}

fn draw_machine(pen: &mut Pen<'_>, area: Area, machine: &Machine, now: u64, hot: bool) {
    pen.fill(area, 10.0, if hot { theme().active } else { theme().panel });
    pen.border(
        area,
        10.0,
        1.0,
        if hot { theme().amber } else { theme().border },
    );
    let icon = icons::of(machine);
    pen.strokes(
        icon,
        (area.left + 16.0, area.top + 16.0),
        28.0,
        theme().amber,
    );
    let left = area.left + 60.0;
    let room = area.right - 16.0 - left;
    let titles = pen.fonts.titles(15.0 * pen.scale);
    let address = machines::short(machine.address);
    let name = shortened(titles, &label(machine), room * pen.scale);
    pen.write(titles, &name, (left, area.top + 9.0), 22.0, theme().text);
    let words = pen.fonts.words(12.0 * pen.scale);
    let mut about = format!("{address}, {}", ago(machine.used, now));
    if let Some(System { name, .. }) = machine.system.as_ref().filter(|s| !s.name.is_empty()) {
        // A long name leaves room for the rest.
        about = format!(", {about}");
        let left = room * pen.scale - words.width(&about);
        about = shortened(words, name, left) + &about;
    }
    let about = about.trim_start_matches([',', ' ']);
    let about = shortened(words, about, room * pen.scale);
    pen.write(words, &about, (left, area.top + 31.0), 18.0, theme().muted);
}

fn draw_form(pen: &mut Pen<'_>, form: &Form, top: f32) {
    let words = pen.fonts.words(13.0 * pen.scale);
    let mut line = |text: &str, at: f32, colour| {
        pen.write(words, text, (EDGE, top + at), LINE, colour);
    };
    line(
        "On the other machine, open the menu of the icon of Remote Host",
        0.0,
        theme().muted,
    );
    line(
        "and pick \"Pair a new machine\". It shows its address and a code.",
        20.0,
        theme().muted,
    );
    if form.busy {
        line("Asking the other machine...", 92.0, theme().text);
        return;
    }
    line("Address", 92.0, theme().text);
    line("Code", 172.0, theme().text);
}

fn draw_edit(pen: &mut Pen<'_>, edit: &Edit, top: f32) {
    let words = pen.fonts.words(13.0 * pen.scale);
    for (text, at) in [
        ("Name", 0.0),
        ("Address", 80.0),
        ("Key", 160.0),
        ("Icon", 238.0),
    ] {
        pen.write(words, text, (EDGE, top + at), LINE, theme().text);
    }
    let numbers = pen.fonts.numbers(12.0 * pen.scale);
    let key = edit.machine.key.to_string();
    let (first, second) = key.split_at(key.len() / 2);
    pen.write(numbers, first, (EDGE, top + 184.0), LINE, theme().muted);
    pen.write(numbers, second, (EDGE, top + 204.0), LINE, theme().muted);
}

/// The text of a page that explains something, in paragraphs.
fn explain(page: &Page, fonts: &Fonts) -> Vec<(String, Colour)> {
    // A long name must not push the text over the buttons.
    let name = |machine: &Machine| shortened(fonts.words(13.0), &label(machine), 160.0);
    match page {
        Page::Delete(machine) => {
            let name = name(machine);
            let gone = format!(
                "This client forgets {name}: its name, its address and its key. To use it again, \
                 you have to pair again."
            );
            let stays = format!(
                "{name} still has this client on its own list. If it should not be able to \
                 connect any more, remove it there too."
            );
            vec![(gone, theme().text), (stays, theme().muted)]
        }
        Page::OtherKey(machine) => {
            let (name, place) = (name(machine), machine.address.ip());
            let what = format!(
                "The machine at {place} is not the {name} that you have paired with. It has \
                 another key. This client has not connected."
            );
            let why = format!(
                "That is normal if Remote Host was installed anew on {name}, or if another \
                 machine has this address now. Otherwise, somebody may be pretending to be {name}."
            );
            let pair = format!(
                "Pairing again is safe: only the machine that shows the code can use it. It takes \
                 the place of {name} in your list."
            );
            let moved = format!(
                "If {name} only has a new address, go back and change it with the three dots."
            );
            vec![
                (what, theme().text),
                (why, theme().muted),
                (pair, theme().muted),
                (moved, theme().muted),
            ]
        }
        Page::List | Page::Pair(_) | Page::Edit(_) => Vec::new(),
    }
}

/// What to call a machine, also if it has no name.
fn label(machine: &Machine) -> String {
    if machine.name.is_empty() {
        machines::short(machine.address)
    } else {
        machine.name.clone()
    }
}

/// Returns where the next one begins.
fn paragraph(pen: &mut Pen<'_>, text: &str, mut top: f32, colour: Colour) -> f32 {
    let words = pen.fonts.words(13.0 * pen.scale);
    for line in words.wrap(text, INNER * pen.scale, 8) {
        pen.write(words, &line, (EDGE, top), LINE, colour);
        top += LINE;
    }
    top + 12.0
}

/// A button with an icon.
fn draw_pick(pen: &mut Pen<'_>, area: Area, icon: &[Stroke], on: bool, hot: bool) {
    let theme = theme();
    pen.fill(area, 6.0, if hot { theme.active } else { theme.panel });
    let (width, edge) = if on {
        (2.0, theme.amber)
    } else {
        (1.0, theme.border)
    };
    pen.border(area, 6.0, width, edge);
    let place = (
        (area.left + area.right) / 2.0 - 9.0,
        (area.top + area.bottom) / 2.0 - 9.0,
    );
    let colour = if on { theme.amber } else { theme.muted };
    pen.strokes(icon, place, 18.0, colour);
}

/// Three dots above each other.
fn draw_dots(pen: &mut Pen<'_>, area: Area, hot: bool) {
    if hot {
        pen.fill(area, 8.0, theme().active);
    }
    let (x, y) = (
        (area.left + area.right) / 2.0,
        (area.top + area.bottom) / 2.0,
    );
    for dot in [-7.0, 0.0, 7.0] {
        let dot = Area::new(x - 2.0, y + dot - 2.0, 4.0, 4.0);
        pen.fill(dot, 2.0, if hot { theme().text } else { theme().muted });
    }
}

fn draw_field(pen: &mut Pen<'_>, area: Area, letters: Letters<'_>, text: &str, focus: bool) {
    pen.fill(area, 6.0, theme().panel);
    pen.border(area, 6.0, 1.0, theme().border);
    let (left, room) = (area.left + 12.0, area.right - area.left - 28.0);
    // The end of a long text is where the user types.
    let mut shown = text;
    while letters.width(shown) / pen.scale > room {
        let mut rest = shown.chars();
        rest.next();
        shown = rest.as_str();
    }
    let height = area.bottom - area.top;
    pen.write(letters, shown, (left, area.top), height, theme().text);
    if focus {
        let at = left + letters.width(shown) / pen.scale + 2.0;
        let mark = Area::new(at, area.top + height / 4.0, 1.5, height / 2.0);
        pen.fill(mark, 0.0, theme().amber);
    }
}

/// Cuts a text that is too long for its place.
fn shortened(letters: Letters<'_>, text: &str, room: f32) -> String {
    if letters.width(text) <= room {
        return text.to_owned();
    }
    let mut short = text.to_owned();
    while short.pop().is_some() {
        let cut = format!("{}...", short.trim_end());
        if letters.width(&cut) <= room {
            return cut;
        }
    }
    short
}

/// What other threads tell the window.
enum Told {
    Connected(Machine),
    System(Machine, System),
    /// The window with the picture is closed.
    Back(Machine, Result<(), End>),
    /// The try with this number has ended.
    Paired(usize, Result<Machine, String>),
}

struct App {
    folder: PathBuf,
    news: EventLoopProxy<Told>,
    fonts: Fonts,
    view: View,
    screen: Option<Face>,
    /// Whether the desktop is light.
    desktop: bool,
    /// The picture of a machine has the desktop, so this window is away.
    away: bool,
    /// Counts the tries to pair.
    tries: usize,
    mouse: (f64, f64),
    held: ModifiersState,
    /// When a click has opened another page.
    turned: Option<Instant>,
    error: Option<Box<dyn Error>>,
}

/// Shows the machines until the user closes the window.
pub fn run(folder: PathBuf) -> Result<(), Box<dyn Error>> {
    system::create_private_folder(&folder)?;
    system::leave_own_terminal();
    let events = EventLoop::<Told>::with_user_event().build()?;
    let mut app = App {
        folder,
        news: events.create_proxy(),
        fonts: Fonts::new(),
        view: View {
            page: Page::List,
            machines: Vec::new(),
            message: None,
            first: 0,
            under_mouse: None,
            focus: None,
            now: today(),
        },
        screen: None,
        desktop: false,
        away: false,
        tries: 0,
        mouse: (0.0, 0.0),
        held: ModifiersState::empty(),
        turned: None,
        error: None,
    };
    app.load();
    events.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

impl App {
    /// Reads the list. The machine that was used last comes first.
    fn load(&mut self) {
        match Machines::new(&self.folder).all() {
            Ok(mut all) => {
                all.sort_by(|a, b| {
                    let names = || a.name.to_lowercase().cmp(&b.name.to_lowercase());
                    b.used.cmp(&a.used).then_with(names)
                });
                self.view.machines = all;
            }
            Err(e) => {
                self.view.machines.clear();
                self.complain(&format!("The list of machines cannot be read. {e}"));
            }
        }
        self.view.first = 0;
        self.view.focus = None;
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
                Some(Spot::Name | Spot::Address | Spot::Code) => CursorIcon::Text,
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

    fn pick(&mut self, spot: Spot) {
        match spot {
            Spot::Machine(at) => return self.connect(at),
            Spot::Pair => self.turn(Page::Pair(Form::default()), Some(Spot::Address)),
            Spot::More(at) => {
                if let Some(machine) = self.view.machines.get(at).cloned() {
                    let edit = Edit {
                        name: machine.name.clone(),
                        address: machines::short(machine.address),
                        icon: machine.icon,
                        machine,
                    };
                    self.turn(Page::Edit(edit), Some(Spot::Name));
                }
            }
            Spot::Name | Spot::Address | Spot::Code => self.view.focus = Some(spot),
            Spot::Auto => self.icon(None),
            Spot::Icon(icon) => self.icon(Some(icon)),
            Spot::Theme => {
                let Some(screen) = &self.screen else { return };
                let picked = light::pick(&screen.window, &self.folder, !is_light(), self.desktop);
                if let Err(e) = picked {
                    self.complain(&format!("The theme cannot be saved. {e}"));
                }
            }
            Spot::Delete => {
                if let Page::Edit(edit) = &self.view.page {
                    // Enter must not delete anything by accident.
                    self.turn(Page::Delete(edit.machine.clone()), Some(Spot::Back));
                }
            }
            Spot::Go => self.go(),
            Spot::Back => self.back(),
        }
        self.redraw();
    }

    fn icon(&mut self, icon: Option<Icon>) {
        if let Page::Edit(edit) = &mut self.view.page {
            edit.icon = icon;
        }
    }

    fn turn(&mut self, page: Page, focus: Option<Spot>) {
        self.view.page = page;
        self.view.message = None;
        self.view.focus = focus;
    }

    /// The main button.
    fn go(&mut self) {
        match self.view.page.clone() {
            Page::List => {}
            Page::Pair(_) => self.pair(),
            Page::Edit(edit) => self.save(&edit),
            Page::Delete(machine) => {
                let result = Machines::new(&self.folder).remove(machine.key);
                self.done(result, &format!("{} is deleted", label(&machine)));
            }
            Page::OtherKey(machine) => {
                let form = Form {
                    address: machines::short(machine.address),
                    ..Form::default()
                };
                self.turn(Page::Pair(form), Some(Spot::Code));
            }
        }
    }

    fn save(&mut self, edit: &Edit) {
        let Some(address) = machines::address(&edit.address) else {
            self.view.focus = Some(Spot::Address);
            return self.complain(NO_ADDRESS);
        };
        let name = edit.name.trim();
        if name.is_empty() {
            self.view.focus = Some(Spot::Name);
            return self.complain("The machine needs a name");
        }
        let result = Machines::new(&self.folder).change(edit.machine.key, name, address, edit.icon);
        self.done(result, &format!("{name} is saved"));
    }

    /// Goes back to the list, if that worked.
    fn done(&mut self, result: Result<(), Box<dyn Error>>, text: &str) {
        match result {
            Ok(()) => {
                self.back();
                self.view.message = Some(Message {
                    good: true,
                    text: text.into(),
                });
            }
            Err(e) => self.complain(&sentence(&e.to_string())),
        }
    }

    fn back(&mut self) {
        // If the host has said yes all the same, the machine is on the list next time.
        self.tries += 1;
        self.view.page = Page::List;
        self.view.message = None;
        self.load();
    }

    fn pair(&mut self) {
        let (address, code) = match self.view.filled() {
            Ok(filled) => filled,
            Err((spot, why)) => {
                self.view.focus = Some(spot);
                return self.complain(why);
            }
        };
        self.tries += 1;
        let (number, folder, news) = (self.tries, self.folder.clone(), self.news.clone());
        let started = thread::Builder::new()
            .name("pairing".into())
            .spawn(move || {
                let result = Machines::new(&folder).all();
                let result = result.and_then(|_| meet(&folder, address, &code));
                let result = result.map_err(|e| sentence(&e.to_string()));
                let _ = news.send_event(Told::Paired(number, result));
            });
        if let Err(e) = started {
            return self.complain(&sentence(&e.to_string()));
        }
        self.view.message = None;
        self.view.focus = None;
        if let Page::Pair(form) = &mut self.view.page {
            form.busy = true;
        }
    }

    fn paired(&mut self, result: Result<Machine, String>) {
        match result {
            Ok(machine) => {
                self.view.page = Page::List;
                self.load();
                self.view.message = Some(Message {
                    good: true,
                    text: format!("Paired with {}. Click it to connect.", machine.name),
                });
                let new = |m: &Machine| m.key == machine.key;
                if let Some(at) = self.view.machines.iter().position(new) {
                    // As if the keyboard had come from the one before.
                    self.view.focus = at.checked_sub(1).map(Spot::Machine);
                    self.view.step(&self.fonts, false, true);
                }
            }
            Err(why) => {
                self.complain(&why);
                self.view.focus = Some(Spot::Code);
                if let Page::Pair(form) = &mut self.view.page {
                    form.busy = false;
                    form.code.clear();
                }
            }
        }
    }

    fn connect(&mut self, at: usize) {
        let Some(machine) = self.view.machines.get(at).cloned() else {
            return;
        };
        let (folder, news) = (self.folder.clone(), self.news.clone());
        let started = thread::Builder::new()
            .name("picture".into())
            .spawn(move || {
                let heard = |what| {
                    let machine = machine.clone();
                    let _ = news.send_event(match what {
                        News::System(system) => Told::System(machine, system),
                        _ => Told::Connected(machine),
                    });
                };
                let result = show(&machine, &folder, heard);
                let _ = news.send_event(Told::Back(machine, result));
            });
        if let Err(e) = started {
            self.complain(&sentence(&e.to_string()));
            return self.redraw();
        }
        self.view.message = None;
        // Hidden windows still take room on some desktops, so it is a new one later.
        self.away = true;
        self.screen = None;
    }

    fn key(&mut self, event: &KeyEvent) {
        let typing = matches!(
            self.view.focus,
            Some(Spot::Name | Spot::Address | Spot::Code)
        );
        match &event.logical_key {
            Key::Named(NamedKey::Backspace) => self.view.erase(self.held.control_key()),
            // Holding one of the others must not do it again and again.
            _ if event.repeat => return,
            Key::Named(NamedKey::Tab) => {
                self.view.step(&self.fonts, self.held.shift_key(), false);
            }
            Key::Named(NamedKey::ArrowDown) => self.view.step(&self.fonts, false, true),
            Key::Named(NamedKey::ArrowUp) => self.view.step(&self.fonts, true, true),
            Key::Named(NamedKey::Escape) if self.view.page != Page::List => self.back(),
            Key::Named(NamedKey::Enter) if typing => self.go(),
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
        self.desktop = light::dress(&window, &self.folder);
        let screen = Face::new(events, window)?;
        // The menu of Windows starts programs minimized, to hide their terminals.
        screen.window.set_minimized(false);
        screen.window.focus_window();
        self.screen = Some(screen);
        // Where the mouse is now, only the next movement tells.
        self.mouse = (-1.0, -1.0);
        // Letting go of a key while this window was away has not reached it.
        self.held = ModifiersState::empty();
        self.redraw();
        Ok(())
    }

    fn open(&mut self, events: &ActiveEventLoop) {
        if self.screen.is_none()
            && !self.away
            && let Err(e) = self.create(events)
        {
            self.error = Some(e);
            events.exit();
        }
    }
}

/// A reason as a sentence of its own.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

impl ApplicationHandler<Told> for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        self.open(events);
    }

    fn user_event(&mut self, events: &ActiveEventLoop, told: Told) {
        match told {
            Told::Connected(machine) => {
                // Only the order of the list depends on it.
                let _ = Machines::new(&self.folder).used(machine.key);
            }
            Told::System(machine, system) => {
                // Only for people to see.
                let _ = Machines::new(&self.folder).runs(machine.key, &system);
            }
            Told::Back(machine, result) => {
                self.away = false;
                self.load();
                match result {
                    Ok(()) => {}
                    Err(End::Failed(why)) => self.complain(&format!("{}: {why}", label(&machine))),
                    Err(End::OtherKey) => self.view.page = Page::OtherKey(machine),
                }
                self.view.now = today();
                self.open(events);
            }
            Told::Paired(number, result) if number == self.tries => {
                self.paired(result);
                self.redraw();
            }
            // The user did not wait for it. If it worked, the list has one more.
            Told::Paired(_, result) => {
                if result.is_ok() && self.view.page == Page::List {
                    self.load();
                    self.redraw();
                }
            }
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
            // Not every desktop says when its theme changes, but the user was away then.
            WindowEvent::ThemeChanged(_) | WindowEvent::Focused(true) => {
                if let Some(screen) = &self.screen {
                    self.desktop = light::dress(&screen.window, &self.folder);
                }
                self.redraw();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::ModifiersChanged(held) => self.held = held.state(),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => self.key(&event),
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
                    if self.view.page == Page::List {
                        self.view.focus = None;
                    }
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

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        if self.screen.is_none() {
            return events.set_control_flow(ControlFlow::Wait);
        }
        let now = today();
        if now.abs_diff(self.view.now) >= REFRESH.as_secs() {
            self.view.now = now;
            self.redraw();
        }
        events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + REFRESH));
    }
}

#[cfg(test)]
mod tests {
    use flow_core::identity::Identity;

    use super::*;

    fn view(machines: usize) -> View {
        let machine = |n: usize| Machine {
            key: Identity::generate().unwrap().0.fingerprint(),
            address: ([10, 0, 0, n as u8], 47600 + n as u16 % 2).into(),
            name: match n {
                0 => "VIGGEN".into(),
                1 => "W".repeat(64),
                2 => String::new(),
                _ => format!("machine {n}"),
            },
            used: n.checked_sub(1).map(|n| n as u64 * 5000),
            system: match n {
                0 => Some(System {
                    kind: System::WINDOWS,
                    name: "Windows 11".into(),
                }),
                1 => Some(System {
                    kind: System::LINUX,
                    name: "openSUSE Tumbleweed with a long name".into(),
                }),
                _ => None,
            },
            icon: n.checked_sub(3).and_then(|n| Icon::ALL.get(n).copied()),
        };
        View {
            page: Page::List,
            machines: (0..machines).map(machine).collect(),
            message: None,
            first: 0,
            under_mouse: None,
            focus: None,
            now: 20_000,
        }
    }

    fn form(address: &str, code: &str) -> Page {
        Page::Pair(Form {
            address: address.into(),
            code: code.into(),
            busy: false,
        })
    }

    #[test]
    fn news_arrive_as_they_were_sent() {
        for news in [
            News::Connected,
            News::OtherKey,
            News::System(System {
                kind: 2,
                name: "Arch Linux".into(),
            }),
            News::Failed("it is gone".into()),
        ] {
            assert_eq!(News::from_line(&news.to_line()), Some(news));
        }
        let evil = News::Failed("a\nconnected\n\u{1b}[2J".into());
        assert_eq!(evil.to_line(), "failed a connected  [2J");
        for line in [
            "",
            "connected 1",
            "hello",
            "failed",
            "system x y",
            "system 70000 y",
        ] {
            assert_eq!(News::from_line(line), None);
        }
    }

    #[test]
    fn times_are_for_people() {
        let now = 1_000_000;
        for (seconds, text) in [
            (0, "used just now"),
            (60, "used 1 minute ago"),
            (3599, "used 59 minutes ago"),
            (7200, "used 2 hours ago"),
            (86_400, "used 1 day ago"),
        ] {
            assert_eq!(ago(Some(now - seconds), now), text);
        }
        // The clock was changed.
        assert_eq!(ago(Some(now + 500), now), "used just now");
        assert_eq!(ago(None, now), "not used yet");
    }

    #[test]
    fn only_what_fits_can_be_typed() {
        let mut view = view(0);
        view.page = form("", "");
        view.focus = Some(Spot::Address);
        "10.0 x\n.0.5é".chars().for_each(|c| view.typed(c));
        assert_eq!(view.page, form("10.0.0.5", ""));
        assert_eq!(view.filled().unwrap_err().0, Spot::Code);
        view.focus = Some(Spot::Code);
        "12 34-5678".chars().for_each(|c| view.typed(c));
        assert_eq!(view.page, form("10.0.0.5", "123456"));
        let (address, _) = view.filled().unwrap();
        assert_eq!(address, "10.0.0.5:47600".parse().unwrap());
        view.erase(false);
        assert_eq!(view.page, form("10.0.0.5", "12345"));
        view.erase(true);
        view.focus = Some(Spot::Address);
        "1".repeat(500).chars().for_each(|c| view.typed(c));
        assert_eq!(view.filled().unwrap_err().0, Spot::Address);
        let Page::Pair(form) = &mut view.page else {
            unreachable!()
        };
        assert_eq!(form.address.len(), MAX_ADDRESS);
        form.busy = true;
        view.erase(true);
        view.typed('1');
        assert!(matches!(&view.page, Page::Pair(f) if f.address.len() == MAX_ADDRESS));
    }

    #[test]
    fn names_are_typed_as_they_are() {
        let mut view = view(1);
        let machine = view.machines[0].clone();
        view.page = Page::Edit(Edit {
            name: String::new(),
            address: String::new(),
            icon: None,
            machine,
        });
        view.focus = Some(Spot::Name);
        "Bølgen 2\u{1b}\n".chars().for_each(|c| view.typed(c));
        view.focus = Some(Spot::Address);
        "10.0.0.7 x".chars().for_each(|c| view.typed(c));
        let texts = |view: &View| match &view.page {
            Page::Edit(edit) => (edit.name.clone(), edit.address.clone()),
            _ => unreachable!(),
        };
        assert_eq!(texts(&view), ("Bølgen 2".into(), "10.0.0.7".into()));
        view.focus = Some(Spot::Name);
        "ø".repeat(99).chars().for_each(|c| view.typed(c));
        assert!(texts(&view).0.len() <= MAX_NAME);
        // Buttons take no letters.
        view.focus = Some(Spot::Delete);
        let before = texts(&view);
        view.typed('a');
        view.erase(true);
        assert_eq!(texts(&view), before);
    }

    #[test]
    fn every_machine_can_be_reached() {
        let fonts = Fonts::new();
        let mut view = view(20);
        view.message = Some(Message {
            good: false,
            text: "long ".repeat(100),
        });
        let room = view.room(&fonts);
        assert!((3..8).contains(&room), "{room}");
        for machine in 0..20 {
            view.step(&fonts, false, true);
            assert_eq!(view.focus, Some(Spot::Machine(machine)));
            let spots = view.spots(&fonts);
            let (spot, area) = spots.iter().find(|(s, _)| Some(*s) == view.focus).unwrap();
            assert!(area.bottom <= HEIGHT && area.right <= WIDTH);
            assert_eq!(
                view.at(&fonts, (area.left + 9.0, area.top + 9.0)),
                Some(*spot)
            );
        }
        view.step(&fonts, false, true);
        assert_eq!(view.focus, Some(Spot::Pair));
        view.step(&fonts, false, true);
        assert_eq!((view.focus, view.first), (Some(Spot::Machine(0)), 0));
        // Tab also reaches what is beside them, and the arrows go on from there.
        view.step(&fonts, false, false);
        assert_eq!(view.focus, Some(Spot::More(0)));
        view.step(&fonts, false, true);
        assert_eq!(view.focus, Some(Spot::Machine(1)));
        view.step(&fonts, true, false);
        view.step(&fonts, true, true);
        assert_eq!((view.focus, view.first), (Some(Spot::Machine(0)), 0));
        (0..99).for_each(|_| view.scroll(&fonts, true));
        assert_eq!(view.first, 20 - room);
        (0..99).for_each(|_| view.scroll(&fonts, false));
        assert_eq!(view.first, 0);
        // Without machines, nothing goes wrong either.
        let mut empty = self::view(0);
        empty.scroll(&fonts, true);
        empty.step(&fonts, true, true);
        assert_eq!(empty.focus, Some(Spot::Pair));
    }

    #[test]
    fn long_names_stay_above_the_buttons() {
        let fonts = Fonts::new();
        let mut machine = view(1).machines.remove(0);
        machine.address = "[2001:db8:1111:2222:3333:4444:5555:6666]:50000"
            .parse()
            .unwrap();
        for name in ["W".repeat(64), "WWWW ".repeat(12), String::new()] {
            machine.name = name;
            for page in [
                Page::Delete(machine.clone()),
                Page::OtherKey(machine.clone()),
            ] {
                let texts = explain(&page, &fonts);
                assert!(!texts.is_empty());
                let height = |text: &str| {
                    let lines = fonts.words(13.0).wrap(text, INNER, 99).len();
                    assert!(lines <= 8, "{text}");
                    lines as f32 * LINE + 12.0
                };
                let all: f32 = texts.iter().map(|(text, _)| height(text)).sum();
                // With a message of two lines above it.
                assert!(TOP + 68.0 + all <= HEIGHT - 52.0, "{all}: {page:?}");
            }
        }
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn every_page_can_be_drawn_in_every_size() {
        let fonts = Fonts::new();
        let message = |good, text: &str| {
            Some(Message {
                good,
                text: text.into(),
            })
        };
        let mut pages = [
            ("empty", view(0)),
            ("list", view(4)),
            ("long", view(30)),
            ("form", view(0)),
            ("busy", view(0)),
            ("edit", view(0)),
            ("delete", view(0)),
            ("other", view(0)),
        ];
        let machine = view(1).machines.remove(0);
        pages[5].1.page = Page::Edit(Edit {
            name: "Viggen in the workshop".into(),
            address: "192.168.1.20".into(),
            icon: Some(Icon::Workshop),
            machine: machine.clone(),
        });
        pages[5].1.focus = Some(Spot::Name);
        pages[6].1.page = Page::Delete(machine.clone());
        pages[6].1.focus = Some(Spot::Back);
        pages[7].1.page = Page::OtherKey(machine);
        pages[1].1.message = message(true, "Paired with VIGGEN. Click it to connect.");
        pages[2].1.message = message(false, "VIGGEN: The other computer did not answer in time");
        pages[2].1.step(&fonts, false, true);
        pages[3].1.page = form("192.168.1.20", "4829");
        pages[3].1.focus = Some(Spot::Code);
        pages[4].1.page = Page::Pair(Form {
            busy: true,
            ..Form::default()
        });
        let folder = std::env::var_os("FLOW_PICTURES").map(PathBuf::from);
        for (light, (name, view)) in [false, true]
            .into_iter()
            .flat_map(|light| pages.iter().map(move |page| (light, page)))
        {
            set_light(light);
            let name = if light {
                format!("{name}-light")
            } else {
                (*name).to_owned()
            };
            for (width, height, scale) in [
                (460, 520, 1.0),
                (920, 1040, 2.0),
                (1, 1, 1.0),
                (900, 300, 1.5),
            ] {
                let canvas = view.draw(&fonts, (width, height), scale);
                assert_eq!(canvas.bytes().len(), (width * height * 4) as usize);
                if let Some(folder) = folder.as_ref().filter(|_| width == 920) {
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let picture = [header.as_bytes(), &canvas.bytes()].concat();
                    std::fs::write(folder.join(format!("{name}.pam")), picture).unwrap();
                }
            }
        }
    }
}
