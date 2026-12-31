//! What both programs say about themselves: version, author, this computer, and everything that
//! is inside them with the licences. Nothing here asks the internet.

use std::iter;

use winit::{event::MouseScrollDelta, keyboard::NamedKey};

use crate::{
    canvas::{Area, Fonts, Letters},
    pen::{BACK, Pen, shortened},
    theme::theme,
};

pub const SOURCE: &str = "https://github.com/Woofson/flow";
pub const COPIED: &str = "Copied, without keys, addresses and names of computers";

/// Only here. Everywhere else, the author is Bolt J Woofson.
const AUTHOR: &str = "Author: Terje Tintin Tinnion";
const CONTACT: &str = "Contact: labs@boop.no";
const LICENCE: &str = "Free software under the AGPL-3.0, without warranty";

/// How much room it needs, in units of the design. A message can be below it.
pub const WIDTH: f32 = 530.0;
pub const HEIGHT: f32 = 518.0;

/// Large enough for the logo with the small squares, on every screen.
const LOGO: f32 = 128.0;
const LINE: f32 = 20.0;
const BUTTONS: f32 = 144.0;
/// What the rest shows: this computer, or what the program is made with.
const TABS: f32 = 188.0;
const COMPUTER: f32 = 228.0;
const OTHERS: f32 = 304.0;
/// How many others there is room for.
const MOST_OTHERS: usize = 5;
/// Where the values begin, beside their names.
const VALUES: f32 = 92.0;
/// The list of what the program is made with, and the text about one of them.
const PART: f32 = 24.0;
const PARTS_SHOWN: usize = 12;
const READ: f32 = COMPUTER + 34.0;
const READ_LINE: f32 = 18.0;
const READ_SHOWN: usize = 14;
/// Leaves room for the mark that shows which part of the text this is.
const READ_WIDTH: f32 = WIDTH - 14.0;

/// Something that is inside a program. The build makes the list, see `crates/licences/list.rs`.
pub struct Part {
    pub name: &'static str,
    /// Empty if we do not know it.
    pub version: &'static str,
    pub licence: &'static str,
    /// Who made it, and where it is.
    pub about: &'static str,
    /// Places in the list of texts.
    pub texts: &'static [usize],
}

impl Part {
    fn title(&self) -> String {
        format!("{} {}", self.name, self.version).trim_end().into()
    }
}

/// Which program this is.
#[derive(Clone, Copy)]
pub struct Program {
    pub name: &'static str,
    /// The version of the package, and the source code it was built from.
    pub version: &'static str,
    pub build: &'static str,
    pub parts: &'static [Part],
    pub texts: &'static [&'static str],
}

impl Program {
    /// For people.
    pub fn version(&self) -> String {
        match self.version {
            "0.0.0" => format!("Not released yet, build {}", self.build),
            version => format!("Version {version}, build {}", self.build),
        }
    }

    /// Everything about a part, in lines of this width.
    fn read(&self, part: &Part, letters: Letters<'_>, width: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let first = format!("Licence: {}\n{}", part.licence, part.about);
        let texts = part.texts.iter().filter_map(|at| self.texts.get(*at));
        let texts = texts.copied();
        for (at, text) in iter::once(first.as_str()).chain(texts).enumerate() {
            if at > 0 {
                lines.extend([String::new(), "_".repeat(24), String::new()]);
            }
            for line in text.lines() {
                wrap(line, letters, width, &mut lines);
            }
        }
        lines
    }
}

/// `Letters::wrap` cuts long text, but nothing may be missing here.
fn wrap(line: &str, letters: Letters<'_>, width: f32, lines: &mut Vec<String>) {
    const MOST: usize = 1000;
    let mut rest = line;
    loop {
        let end = rest.char_indices().nth(MOST).map(|(at, _)| at);
        // Between two words, if there are any.
        let end = end.map(|end| match rest[..end].rfind(' ') {
            Some(space) if space > 0 => space,
            _ => end,
        });
        let (now, later) = rest.split_at(end.unwrap_or(rest.len()));
        let wrapped = letters.wrap(now, width, usize::MAX);
        if wrapped.is_empty() {
            lines.push(String::new());
        }
        lines.extend(wrapped);
        if later.is_empty() {
            return;
        }
        rest = later;
    }
}

/// A name and what is known about it.
pub type Row = (String, String);

/// What is known about this computer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// At most three.
    pub computer: Vec<Row>,
    /// Other computers with a title, or a text if there are none.
    pub others: Option<(&'static str, Vec<Row>, &'static str)>,
}

/// What can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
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
}

impl Spot {
    /// Whether the second half of a double click would do something else.
    pub fn turns(self) -> bool {
        matches!(self, Self::Source | Self::Part(_) | Self::Parts)
    }
}

/// The page, in a window of either program.
pub struct About {
    program: Program,
    /// Where it begins in the window.
    corner: (f32, f32),
    /// Whether it shows what the program is made with, and the first part that it shows.
    made_with: bool,
    first: usize,
    /// The part whose licence is open, with its lines and the first one that is shown.
    reading: Option<(usize, Vec<String>, usize)>,
}

impl About {
    pub fn new(program: Program, corner: (f32, f32)) -> Self {
        Self {
            program,
            corner,
            made_with: false,
            first: 0,
            reading: None,
        }
    }

    /// As it was at first.
    pub fn reset(&mut self) {
        *self = Self::new(self.program, self.corner);
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Moves the text or the list by so many lines.
    fn roll(&mut self, by: isize) {
        let (first, all, shown) = match &mut self.reading {
            Some((_, lines, first)) => (first, lines.len(), READ_SHOWN),
            None => (&mut self.first, self.program.parts.len(), PARTS_SHOWN),
        };
        let last = all.saturating_sub(shown);
        *first = first.saturating_add_signed(by).min(last);
    }

    /// Moves with the wheel or a touchpad. Returns whether there was something to move.
    pub fn wheel(&mut self, delta: MouseScrollDelta) -> bool {
        // A touchpad says it much more often than a wheel.
        let (y, lines) = match delta {
            MouseScrollDelta::LineDelta(_, y) => (f64::from(y), 3),
            MouseScrollDelta::PixelDelta(by) => (by.y, 1),
        };
        if y == 0.0 || !self.made_with {
            return false;
        }
        self.roll(if y < 0.0 { lines } else { -lines });
        true
    }

    /// Moves with the keyboard. Returns whether this key does that here.
    pub fn key(&mut self, key: NamedKey) -> bool {
        let page = PARTS_SHOWN as isize;
        let by = match key {
            NamedKey::ArrowDown if self.is_reading() => 1,
            NamedKey::ArrowUp if self.is_reading() => -1,
            NamedKey::PageDown if self.made_with => page,
            NamedKey::PageUp if self.made_with => -page,
            _ => return false,
        };
        self.roll(by);
        true
    }

    /// Something that is there after the list has moved, for the keyboard: Enter must not open
    /// what nobody sees.
    pub fn shown(&self, spot: Spot) -> Spot {
        match spot {
            Spot::Part(at) => Spot::Part(at.clamp(self.first, self.first + PARTS_SHOWN - 1)),
            spot => spot,
        }
    }

    /// Moves the list so far that it shows what the keyboard has reached.
    pub fn reveal(&mut self, spot: Spot) {
        if let Spot::Part(at) = spot {
            let first = (at + 1).saturating_sub(PARTS_SHOWN);
            self.first = self.first.clamp(first, at);
        }
    }

    /// Does what this asks for, and returns where the keyboard goes on. The program itself has
    /// to open the source code and to copy.
    pub fn pick(&mut self, spot: Spot, fonts: &Fonts) -> Spot {
        match spot {
            Spot::Source | Spot::Copy => spot,
            Spot::Tab(made_with) => {
                self.made_with = made_with;
                self.reading = None;
                spot
            }
            Spot::Part(at) => {
                let Some(part) = self.program.parts.get(at) else {
                    return spot;
                };
                let lines = self.program.read(part, fonts.words(12.0), READ_WIDTH);
                self.reading = Some((at, lines, 0));
                Spot::Parts
            }
            Spot::Parts => match self.reading.take() {
                Some((at, ..)) => Spot::Part(at),
                None => Spot::Tab(true),
            },
        }
    }

    fn area(&self, left: f32, top: f32, width: f32, height: f32) -> Area {
        Area::new(self.corner.0 + left, self.corner.1 + top, width, height)
    }

    /// In units of the design.
    pub fn spots(&self) -> Vec<(Spot, Area)> {
        let mut spots = vec![
            (Spot::Source, self.area(0.0, BUTTONS, 120.0, 32.0)),
            (Spot::Copy, self.area(128.0, BUTTONS, 150.0, 32.0)),
            (Spot::Tab(false), self.area(0.0, TABS, 120.0, 28.0)),
            (Spot::Tab(true), self.area(128.0, TABS, 150.0, 28.0)),
        ];
        if self.is_reading() {
            spots.push((Spot::Parts, self.area(0.0, COMPUTER, WIDTH, 28.0)));
        } else if self.made_with {
            let shown = (self.first..self.program.parts.len()).take(PARTS_SHOWN);
            spots.extend(shown.enumerate().map(|(line, at)| {
                let top = COMPUTER + line as f32 * PART;
                (Spot::Part(at), self.area(0.0, top, WIDTH - 10.0, PART))
            }));
        }
        spots
    }

    /// In the order of the keyboard, also the parts that the list does not show now.
    pub fn order(&self) -> Vec<Spot> {
        let spots = self.spots().into_iter().map(|(spot, _)| spot);
        let mut order: Vec<_> = spots.filter(|s| !matches!(s, Spot::Part(_))).collect();
        if self.made_with && !self.is_reading() {
            order.extend((0..self.program.parts.len()).map(Spot::Part));
        }
        order
    }

    /// Everything that cannot be clicked.
    pub fn draw(&self, pen: &mut Pen<'_>, facts: &Facts) {
        let logo = pen.place(self.area(0.0, 0.0, LOGO, LOGO));
        pen.canvas.logo(logo);
        let titles = pen.fonts.titles(20.0 * pen.scale);
        let words = pen.fonts.words(13.0 * pen.scale);
        let place = self.at(LOGO + 16.0, 6.0);
        pen.write(titles, self.program.name, place, 28.0, theme().text);
        let version = self.program.version();
        let about = [&version, AUTHOR, CONTACT, LICENCE];
        for (at, text) in about.into_iter().enumerate() {
            let place = self.at(LOGO + 16.0, 36.0 + at as f32 * LINE);
            pen.write(words, text, place, LINE, theme().muted);
        }

        let mark = self.corner.0 + WIDTH - 3.0;
        match &self.reading {
            Some((_, lines, first)) => {
                let words = pen.fonts.words(12.0 * pen.scale);
                for (at, line) in lines.iter().skip(*first).take(READ_SHOWN).enumerate() {
                    let place = self.at(0.0, READ + at as f32 * READ_LINE);
                    pen.write(words, line, place, READ_LINE, theme().muted);
                }
                let height = READ_SHOWN as f32 * READ_LINE;
                let shown = (*first, READ_SHOWN, lines.len());
                pen.mark(mark, (self.corner.1 + READ, height), shown);
            }
            None if self.made_with => {
                let height = PARTS_SHOWN as f32 * PART;
                let shown = (self.first, PARTS_SHOWN, self.program.parts.len());
                pen.mark(mark, (self.corner.1 + COMPUTER, height), shown);
            }
            None => self.draw_facts(pen, facts),
        }
    }

    fn at(&self, left: f32, top: f32) -> (f32, f32) {
        (self.corner.0 + left, self.corner.1 + top)
    }

    fn draw_facts(&self, pen: &mut Pen<'_>, facts: &Facts) {
        for (at, row) in facts.computer.iter().enumerate() {
            self.draw_row(pen, row, COMPUTER + at as f32 * LINE);
        }
        let Some((title, rows, none)) = &facts.others else {
            return;
        };
        let titles = pen.fonts.titles(13.0 * pen.scale);
        pen.write(titles, title, self.at(0.0, OTHERS), LINE, theme().text);
        let top = |at: usize| OTHERS + 24.0 + at as f32 * LINE;
        for (at, row) in rows.iter().take(MOST_OTHERS).enumerate() {
            self.draw_row(pen, row, top(at));
        }
        let more = match rows.len() {
            0 => (*none).to_owned(),
            all if all > MOST_OTHERS => format!("and {} more", all - MOST_OTHERS),
            _ => return,
        };
        let words = pen.fonts.words(13.0 * pen.scale);
        let place = self.at(0.0, top(rows.len().min(MOST_OTHERS)));
        pen.write(words, &more, place, LINE, theme().muted);
    }

    fn draw_row(&self, pen: &mut Pen<'_>, (name, value): &Row, top: f32) {
        let (words, scale) = (pen.fonts.words(13.0 * pen.scale), pen.scale);
        let name = shortened(words, name, (VALUES - 10.0) * scale);
        pen.write(words, &name, self.at(0.0, top), LINE, theme().muted);
        let value = shortened(words, value, (WIDTH - VALUES) * scale);
        pen.write(words, &value, self.at(VALUES, top), LINE, theme().text);
    }

    pub fn draw_spot(&self, pen: &mut Pen<'_>, spot: Spot, area: Area, hot: bool) {
        let (fonts, scale) = (pen.fonts, pen.scale);
        match spot {
            Spot::Source => pen.button(area, "Source code", false, hot),
            Spot::Copy => pen.button(area, "Copy for a report", false, hot),
            Spot::Tab(made_with) => {
                let text = match made_with {
                    true => "Made with",
                    false => "This computer",
                };
                pen.choice(area, text, self.made_with == made_with, hot);
            }
            Spot::Part(at) => {
                if hot {
                    pen.fill(area, 6.0, theme().active);
                }
                let Some(part) = self.program.parts.get(at) else {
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
            Spot::Parts => {
                if hot {
                    pen.fill(area, 6.0, theme().active);
                }
                let colour = if hot { theme().text } else { theme().muted };
                pen.strokes(&BACK, (area.left + 6.0, area.top + 6.0), 16.0, colour);
                let part = self.reading.as_ref().map(|(at, ..)| *at);
                let part = part.and_then(|at| self.program.parts.get(at));
                let titles = fonts.titles(13.0 * scale);
                let title = part.map(Part::title).unwrap_or_default();
                let title = shortened(titles, &title, (WIDTH - 40.0) * scale);
                let place = (area.left + 30.0, area.top);
                pen.write(titles, &title, place, 28.0, theme().text);
            }
        }
    }
}

/// For the tests of both programs, with their own lists.
pub fn check(program: Program) {
    let fonts = Fonts::new();
    let words = |text: &str| -> String { text.split_whitespace().collect() };
    assert!(program.parts.len() > PARTS_SHOWN);
    for text in program.texts {
        let mut lines = Vec::new();
        for line in text.lines() {
            wrap(line, fonts.words(12.0), READ_WIDTH, &mut lines);
        }
        let fits = |line: &String| fonts.words(12.0).width(line) <= READ_WIDTH;
        assert!(lines.iter().all(fits));
        assert_eq!(words(&lines.concat()), words(text), "something is missing");
    }
    for part in program.parts {
        assert!(!part.texts.is_empty(), "{}", part.name);
        assert!(part.texts.iter().all(|at| *at < program.texts.len()));
    }
    let version = program.version();
    let version = version.trim_end_matches(", with changes").to_owned() + ", with changes";
    for text in [&version, AUTHOR, CONTACT, LICENCE] {
        let width = fonts.words(13.0).width(text);
        assert!(width <= WIDTH - LOGO - 16.0, "{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn part(name: &'static str, texts: &'static [usize]) -> Part {
        Part {
            name,
            version: "1.0",
            licence: "MIT",
            about: "Somebody",
            texts,
        }
    }
    static PARTS: [Part; 30] = [const { part("something", &[0, 1]) }; 30];
    static TEXTS: [&str; 2] = [
        "Short",
        "One\nline\nafter\nanother\n\n1\n2\n3\n4\n5\n6\n7\n8\n9",
    ];

    fn about() -> About {
        let program = Program {
            name: "Remote",
            version: "0.0.0",
            build: "1234567 of 2026-12-31",
            parts: &PARTS,
            texts: &TEXTS,
        };
        check(program);
        About::new(program, (20.0, 20.0))
    }

    fn parts(about: &About) -> Vec<usize> {
        let spots = about.spots().into_iter();
        let parts = spots.filter_map(|(spot, _)| match spot {
            Spot::Part(at) => Some(at),
            _ => None,
        });
        parts.collect()
    }

    #[test]
    fn everything_has_its_place() {
        const { assert!(36.0 + 4.0 * LINE <= BUTTONS && LOGO <= BUTTONS) };
        const { assert!(OTHERS + 24.0 + (MOST_OTHERS + 1) as f32 * LINE <= HEIGHT) };
        const { assert!(COMPUTER + 3.0 * LINE <= OTHERS) };
        const { assert!(COMPUTER + PARTS_SHOWN as f32 * PART <= HEIGHT) };
        const { assert!(READ + READ_SHOWN as f32 * READ_LINE <= HEIGHT) };
        let logo = |size: usize| flow_core::logo::logo(size).unwrap();
        assert!(std::ptr::eq(logo(LOGO as usize), logo(1000)));
        let mut lines = Vec::new();
        let long = "ø".repeat(2500);
        wrap(&long, Fonts::new().words(12.0), 500.0, &mut lines);
        assert_eq!(lines.concat(), long);
    }

    #[test]
    fn the_list_moves_and_opens() {
        let (fonts, mut about) = (Fonts::new(), about());
        let wheel = |lines: f32| MouseScrollDelta::LineDelta(0.0, lines);
        assert!(parts(&about).is_empty() && !about.wheel(wheel(-1.0)));
        assert!(!about.key(NamedKey::PageDown));
        about.pick(Spot::Tab(true), &fonts);
        assert_eq!(parts(&about), (0..PARTS_SHOWN).collect::<Vec<_>>());
        assert!(about.wheel(wheel(-1.0)) && !about.wheel(wheel(0.0)));
        assert_eq!(parts(&about)[0], 3);
        assert_eq!(about.shown(Spot::Part(1)), Spot::Part(3));
        assert_eq!(about.shown(Spot::Part(29)), Spot::Part(14));
        assert_eq!(about.shown(Spot::Copy), Spot::Copy);
        about.roll(isize::MAX);
        assert_eq!(parts(&about).last(), Some(&29));
        about.roll(isize::MIN);
        assert_eq!(parts(&about)[0], 0);
        // The keyboard reaches every one, and the list shows it.
        let order = about.order();
        assert_eq!(order.len(), 4 + 30);
        for spot in order.into_iter().chain([Spot::Part(0)]) {
            about.reveal(spot);
            assert!(about.spots().iter().any(|(shown, _)| *shown == spot));
        }
        // A licence is open: to its end, and not further.
        about.roll(5);
        assert_eq!(about.pick(Spot::Part(7), &fonts), Spot::Parts);
        assert!(about.is_reading() && parts(&about).is_empty());
        for _ in 0..99 {
            assert!(about.key(NamedKey::ArrowDown));
        }
        let (_, lines, first) = about.reading.as_ref().unwrap();
        assert_eq!(*first, lines.len() - READ_SHOWN);
        assert_eq!(about.pick(Spot::Parts, &fonts), Spot::Part(7));
        assert_eq!(parts(&about)[0], 5);
        assert!(!about.key(NamedKey::ArrowDown));
        about.pick(Spot::Part(99), &fonts);
        assert!(!about.is_reading());
        about.reset();
        assert!(parts(&about).is_empty());
    }
}
