//! What lies on top of the video: short messages, and a card for longer waits. Colours,
//! icons and sizes are those of Remote and Brum.

use std::sync::Arc;

use flow_draw::{
    canvas::{Area, Canvas, Colour, Fonts, Letters, Stroke},
    theme::*,
};

use crate::{
    bar::{Bar, Face, Item, Spot, Tip, draw_bar, draw_menu, draw_tip},
    error::Error,
};

/// Remote blurs what is behind its messages. That would cost time for every picture, so
/// they are more solid here.
pub(crate) const SOLID: f32 = 0.93;

/// Room for shadows on every side.
const MARGIN: f32 = 40.0;
/// Between a message and the edges of the window.
const EDGE: f32 = 16.0;
const TOAST_WIDTH: f32 = 560.0;
const CARD_WIDTH: f32 = 400.0;
const MOST_LINES: usize = 6;
/// The newest messages.
const TOASTS: usize = 3;
/// These, the logo, a card, the overlay, the toolbar and the words about one of its
/// buttons.
pub const LAYERS: usize = TOASTS + 5;

/// What kind of message it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Warning,
    Danger,
}

/// A short message that goes away by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub tone: Tone,
    /// Keys to press together, shown before the text.
    pub keys: &'static [&'static str],
    pub text: String,
}

/// Stays while we wait, or for good when the connection has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub kind: Kind,
    pub title: String,
    pub text: String,
    /// Small, at the right of the title.
    pub aside: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The icon turns, one eighth with each step.
    Waiting {
        step: u8,
    },
    Ended,
}

/// The overlay with numbers. Dots without a tone are grey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stats {
    Small {
        tone: Option<Tone>,
        parts: [String; 3],
    },
    Full {
        tone: Option<Tone>,
        title: String,
        /// Such as the codec.
        labels: Vec<String>,
        line: String,
        rows: Vec<Row>,
        facts: Vec<(&'static str, String)>,
    },
}

/// How long one part of the way takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: &'static str,
    pub typical: String,
    /// For 95% of all pictures.
    pub most: String,
    pub tone: Option<Tone>,
    /// More visible than the others.
    pub strong: bool,
}

/// Everything that lies on top of the video at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    /// There is no video, so the logo is shown.
    pub logo: bool,
    pub stats: Option<Stats>,
    pub card: Option<Card>,
    /// From top to bottom, with how much of each has come in or is left, from 0 to 1.
    pub toasts: Vec<(Toast, f32)>,
    pub bar: Option<Bar>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece {
    Stats(Stats),
    Toast(Toast),
    Card(Card),
    Bar(Face),
    Tip(Tip),
    /// With the line that has the mouse.
    Menu(Vec<Item>, Option<usize>),
    Logo {
        /// Whether there is something to read below it.
        words: bool,
    },
}

/// The scale as the desktop gives it, without impossible ones.
pub(crate) fn sane(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(0.5, 5.0)
    } else {
        1.0
    }
}

/// How large things are in this window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Room {
    /// Pixels for each unit of the design.
    scale: f32,
    /// The width of the window in units.
    width: f32,
}

impl Room {
    fn new(window: (u32, u32), scale: f32) -> Self {
        let scale = sane(scale);
        // Wider windows make no difference, so nothing has to be drawn again for them.
        let width = (window.0 as f32 / scale).min(TOAST_WIDTH + 2.0 * EDGE);
        Self { scale, width }
    }

    fn at_most(self, width: f32) -> f32 {
        width.min(self.width - 2.0 * EDGE).max(120.0)
    }
}

impl Tone {
    fn colour(self) -> Colour {
        match self {
            Self::Info => theme().blue,
            Self::Success => theme().green,
            Self::Warning => theme().amber,
            Self::Danger => theme().red,
        }
    }

    /// The icons of Remote's messages.
    fn icon(self) -> &'static [Stroke] {
        use Stroke::{Line, Ring};
        match self {
            Self::Info => &[
                Ring([12.0, 12.0, 9.0]),
                Line([12.0, 11.0, 12.0, 16.0]),
                Line([12.0, 8.0, 12.01, 8.0]),
            ],
            Self::Success => &[Line([6.0, 12.5, 10.0, 16.5]), Line([10.0, 16.5, 18.0, 8.0])],
            Self::Warning => &[
                Line([12.0, 4.0, 3.0, 20.0]),
                Line([3.0, 20.0, 21.0, 20.0]),
                Line([21.0, 20.0, 12.0, 4.0]),
                Line([12.0, 10.0, 12.0, 14.0]),
                Line([12.0, 17.0, 12.01, 17.0]),
            ],
            Self::Danger => &[Line([8.0, 8.0, 16.0, 16.0]), Line([16.0, 8.0, 8.0, 16.0])],
        }
    }
}

/// The icon `loader` of Lucide, clockwise from the top.
const SPOKES: [[f32; 4]; 8] = [
    [12.0, 2.0, 12.0, 6.0],
    [16.2, 7.8, 19.1, 4.9],
    [18.0, 12.0, 22.0, 12.0],
    [16.2, 16.2, 19.1, 19.1],
    [12.0, 18.0, 12.0, 22.0],
    [4.9, 19.1, 7.8, 16.2],
    [2.0, 12.0, 6.0, 12.0],
    [4.9, 4.9, 7.8, 7.8],
];

/// The icon `circle-x` of Lucide.
const CROSS: [Stroke; 3] = [
    Stroke::Ring([12.0, 12.0, 10.0]),
    Stroke::Line([15.0, 9.0, 9.0, 15.0]),
    Stroke::Line([9.0, 9.0, 15.0, 15.0]),
];

/// A finished drawing, which may be shown for a long time.
pub(crate) struct Drawing {
    pub size: (u32, u32),
    /// Red, green, blue and how solid it is, for each pixel.
    pub bytes: Vec<u8>,
}

pub(crate) struct Layer {
    pub drawing: Arc<Drawing>,
    pub place: Place,
    /// From 0 to 1.
    pub visible: f32,
    /// It changes again right away.
    pub moving: bool,
}

/// Everything on top of the video, ready to be shown.
#[derive(Default)]
pub struct Scene(pub(crate) Vec<Layer>);

impl Scene {
    /// Whether it changes again right away.
    pub fn is_moving(&self) -> bool {
        self.0.iter().any(|layer| layer.moving)
    }
}

/// Makes the drawings. This takes several milliseconds, so it should not happen on the
/// thread that shows video.
pub struct Artist {
    fonts: Fonts,
    /// What is visible now, because most of it only moves or stays.
    done: Vec<(Piece, Room, Arc<Drawing>)>,
    /// The theme that they have.
    light: bool,
}

impl Artist {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            fonts: Fonts::new(),
            done: Vec::new(),
            light: is_light(),
        })
    }

    /// `scale` is how large the desktop wants things to be, usually 1.
    pub fn paint(&mut self, notice: Notice, window: (u32, u32), scale: f32) -> Scene {
        let room = Room::new(window, scale);
        let light = is_light();
        if std::mem::replace(&mut self.light, light) != light {
            self.done.clear();
        }
        let old = std::mem::take(&mut self.done);
        // The size of what is there, and the drawing.
        let mut make = |piece: Piece, room: Room| {
            let same = old.iter().find(|(p, r, _)| *p == piece && *r == room);
            let drawing = same.map_or_else(
                || {
                    let canvas = draw(&piece, room, &self.fonts);
                    Arc::new(Drawing {
                        size: canvas.size(),
                        bytes: canvas.bytes(),
                    })
                },
                |(_, _, drawing)| drawing.clone(),
            );
            self.done.push((piece, room, drawing.clone()));
            drawing
        };
        let stats = notice.stats.map(|stats| make(Piece::Stats(stats), room));
        let card = notice.card.map(|card| make(Piece::Card(card), room));
        // The newest are at the end.
        let skipped = notice.toasts.len().saturating_sub(TOASTS);
        let toasts = notice.toasts.into_iter().skip(skipped);
        let toasts: Vec<_> = toasts
            .map(|(toast, visible)| (make(Piece::Toast(toast), room), visible.clamp(0.0, 1.0)))
            .collect();

        let sizes: Vec<_> = toasts.iter().map(|(d, part)| (d.size, *part)).collect();
        let only = |part: &Option<Arc<Drawing>>| part.as_ref().map(|drawing| drawing.size);
        let bar = notice.bar;
        let taken = bar.as_ref().map(|bar| bar.place(window, scale));
        let places = arrange(
            [only(&stats), only(&card)],
            &sizes,
            window,
            room.scale,
            taken,
        );
        let (has_stats, card_too) = (stats.is_some(), card.clone());
        let parts = stats.into_iter().chain(card).map(|drawing| (drawing, 1.0));
        let layers = parts.chain(toasts).zip(places);
        let mut layers: Vec<Layer> = layers
            .map(|((drawing, visible), place)| Layer {
                drawing,
                place,
                visible,
                moving: visible < 1.0,
            })
            .collect();

        if notice.logo {
            // Above the card, which comes after the overlay.
            let card = only(&card_too).map(|_| layers[usize::from(has_stats)].place);
            let drawing = make(
                Piece::Logo {
                    words: card.is_none(),
                },
                room,
            );
            if let Some(place) = logo_place(drawing.size, card, window, room.scale) {
                let layer = Layer {
                    drawing,
                    place,
                    visible: 1.0,
                    moving: false,
                };
                layers.insert(0, layer);
            }
        }
        if let Some(bar) = bar {
            let unit = bar.unit(window, scale);
            let room = Room {
                scale: unit,
                width: 0.0,
            };
            let margin = margin(unit);
            let [left, top, ..] = bar.place(window, scale);
            let drawing = make(Piece::Bar(bar.face.clone()), room);
            let (width, height) = drawing.size;
            layers.push(Layer {
                place: [left - margin, top - margin, width as f32, height as f32],
                drawing,
                visible: bar.visible.clamp(0.0, 1.0),
                moving: bar.dragged,
            });
            if let Some(([left, top, ..], unit)) = bar.menu_place(window, scale) {
                let over = match bar.face.over {
                    Some(Spot::Item(line)) => Some(line),
                    _ => None,
                };
                let room = Room {
                    scale: unit,
                    width: 0.0,
                };
                let drawing = make(Piece::Menu(bar.menu.clone(), over), room);
                let margin = self::margin(unit);
                let (width, height) = drawing.size;
                layers.push(Layer {
                    place: [left - margin, top - margin, width as f32, height as f32],
                    drawing,
                    visible: 1.0,
                    moving: false,
                });
            }
            if let Some(tip) = bar.tip() {
                let drawing = make(Piece::Tip(tip), room);
                layers.push(Layer {
                    place: bar.tip_place(drawing.size, margin, window, scale),
                    drawing,
                    visible: 1.0,
                    moving: false,
                });
            }
        }
        Scene(layers)
    }
}

fn mix(a: Colour, part: f32, b: Colour) -> Colour {
    [0, 1, 2].map(|i| a[i] * part + b[i] * (1.0 - part))
}

/// How far the drawing reaches beyond what it shows, in pixels.
fn margin(scale: f32) -> f32 {
    (MARGIN * scale).round()
}

fn draw(piece: &Piece, room: Room, fonts: &Fonts) -> Canvas {
    match piece {
        Piece::Toast(toast) => draw_toast(toast, room, fonts),
        Piece::Card(card) => draw_card(card, room, fonts),
        Piece::Stats(Stats::Small { tone, parts }) => draw_pill(*tone, parts, room, fonts),
        Piece::Stats(stats) => draw_stats(stats, room, fonts),
        Piece::Bar(face) => draw_bar(face, room.scale),
        Piece::Tip(tip) => draw_tip(*tip, room.scale, fonts),
        Piece::Menu(items, over) => draw_menu(items, *over, room.scale, fonts),
        Piece::Logo { words } => draw_start(*words, room.scale, fonts),
    }
}

/// Room for a box of this size in units, and the box itself.
pub(crate) fn start(scale: f32, width: f32, height: f32) -> (Canvas, Area) {
    let (width, height) = ((width * scale).ceil(), (height * scale).ceil());
    let margin = margin(scale);
    let whole = |length: f32| (length + 2.0 * margin) as usize;
    let canvas = Canvas::new(whole(width), whole(height));
    (canvas, Area::new(margin, margin, width, height))
}

fn draw_toast(toast: &Toast, room: Room, fonts: &Fonts) -> Canvas {
    const SIZE: f32 = 12.5;
    const LINE: f32 = SIZE * 1.4;
    const ICON: f32 = 20.0;
    const GAP: f32 = 10.0;
    const KEY: f32 = 20.0;
    const BETWEEN_KEYS: f32 = 4.0;
    // At the left, right, and both above and below, with the border.
    const PADDING: [f32; 3] = [13.0, 17.0, 10.0];

    let s = room.scale;
    let words = fonts.words(SIZE);
    let caps = fonts.numbers(11.0);
    let key_width = |key: &str| (caps.width(key) + 14.0).max(18.0);
    let keys: f32 = toast
        .keys
        .iter()
        .map(|key| key_width(key) + BETWEEN_KEYS)
        .sum();
    let keys = if keys > 0.0 {
        keys - BETWEEN_KEYS + GAP
    } else {
        0.0
    };
    let before = PADDING[0] + ICON + GAP + keys;
    let space = (room.at_most(TOAST_WIDTH) - before - PADDING[1]).max(80.0);
    let lines = words.wrap(&toast.text, space, MOST_LINES);
    let text = lines.iter().map(|line| words.width(line));
    let text = text.fold(0.0, f32::max);
    let inner = (lines.len() as f32 * LINE).max(ICON);
    let (width, height) = (before + text + PADDING[1], inner + 2.0 * PADDING[2]);

    let (mut canvas, area) = start(s, width, height);
    let (tone, radius) = (toast.tone.colour(), 10.0 * s);
    canvas.shadow(
        area,
        radius,
        (10.0 * s, 30.0 * s),
        BLACK,
        0.35 * theme().shade,
    );
    canvas.shadow(area, radius, (0.0, 18.0 * s), tone, 0.16);
    canvas.fill(area, radius, |x, y| {
        let down = (y - area.top) / (area.bottom - area.top);
        let light = 0.07 * (1.0 - down / 0.6).max(0.0);
        let inside = mix(WHITE, light, theme().panel);
        // The coloured edge, and its glow.
        let along = (x - area.left) / s;
        let glow = 0.35 * (1.0 - (along - 3.0) / 8.0).clamp(0.0, 1.0);
        let edge = (3.5 - along).clamp(0.0, 1.0);
        let solid = SOLID + (1.0 - SOLID) * edge;
        (mix(tone, edge.max(glow), inside), solid)
    });
    canvas.border(
        area,
        radius,
        s.max(1.0),
        mix(tone, 0.42, theme().border),
        1.0,
    );

    let at = |x: f32, y: f32| (area.left + x * s, area.top + y * s);
    let middle = height / 2.0;
    let (left, top) = at(PADDING[0], middle - ICON / 2.0);
    let round = Area::new(left, top, ICON * s, ICON * s);
    canvas.fill(round, ICON / 2.0 * s, |_, _| (tone, 0.16));
    let icon = toast.tone.icon().iter().map(|stroke| (*stroke, 1.0));
    canvas.icon((left + 4.0 * s, top + 4.0 * s), 12.0 * s, 2.6, tone, icon);

    let mut x = PADDING[0] + ICON + GAP;
    for key in toast.keys {
        let (left, top) = at(x, middle - KEY / 2.0);
        let (left, top) = (left.round(), top.round());
        let cap = Area::new(left, top, (key_width(key) * s).round(), (KEY * s).round());
        canvas.fill(cap, 4.0 * s, |_, _| (theme().active, 1.0));
        canvas.border(cap, 4.0 * s, s.max(1.0), theme().border, 1.0);
        // The lower edge is thicker, so that it looks like a key.
        let low = cap.bottom - 2.0 * s;
        canvas.fill(cap, 4.0 * s, |_, y| {
            (theme().border, if y > low { 1.0 } else { 0.0 })
        });
        let inside = (key_width(key) - caps.width(key)) / 2.0 * s;
        let letters = fonts.numbers(11.0 * s);
        canvas.write(
            letters,
            key,
            (left + inside, top),
            (KEY - 1.0) * s,
            theme().text,
        );
        x += key_width(key) + BETWEEN_KEYS;
    }
    let first = middle - lines.len() as f32 * LINE / 2.0;
    for (i, line) in lines.iter().enumerate() {
        let place = at(before, first + i as f32 * LINE);
        canvas.write(fonts.words(SIZE * s), line, place, LINE * s, theme().text);
    }
    canvas
}

fn draw_card(card: &Card, room: Room, fonts: &Fonts) -> Canvas {
    const TITLE: f32 = 42.0;
    const PADDING: f32 = 16.0;
    const SIZE: f32 = 13.0;
    const LINE: f32 = SIZE * 1.5;
    const ICON: f32 = 14.0;
    const GAP: f32 = 8.0;
    const ASIDE: f32 = 12.0;

    let s = room.scale;
    let width = room.at_most(CARD_WIDTH);
    let lines = fonts
        .words(SIZE)
        .wrap(&card.text, width - 2.0 * PADDING, MOST_LINES);
    let height = TITLE + 2.0 * PADDING + lines.len() as f32 * LINE;
    let (mut canvas, area) = start(s, width, height);
    let radius = 8.0 * s;
    canvas.shadow(
        area,
        radius,
        (8.0 * s, 30.0 * s),
        BLACK,
        0.6 * theme().shade,
    );
    let line = area.top + (TITLE * s).round();
    canvas.fill(area, radius, |_, y| {
        let thick = s.max(1.0).round();
        let colour = if y < line - thick {
            theme().header
        } else if y < line {
            theme().border
        } else {
            theme().panel
        };
        (colour, SOLID)
    });
    canvas.border(area, radius, s.max(1.0), theme().border, 1.0);

    let at = |x: f32, y: f32| (area.left + x * s, area.top + y * s);
    let place = at(PADDING, (TITLE - ICON) / 2.0);
    match card.kind {
        Kind::Waiting { step } => {
            let spokes = SPOKES.iter().enumerate().map(|(i, spoke)| {
                // The one that is at `step` is bright, those behind it fade.
                let behind = (usize::from(step % 8) + 8 - i) % 8;
                (Stroke::Line(*spoke), 1.0 - behind as f32 * 0.11)
            });
            canvas.icon(place, ICON * s, 2.0, theme().amber, spokes);
        }
        Kind::Ended => {
            let cross = CROSS.map(|stroke| (stroke, 1.0));
            canvas.icon(place, ICON * s, 2.0, theme().red, cross);
        }
    }
    let aside = fonts.numbers(ASIDE).width(&card.aside);
    let space = width - 2.0 * PADDING - ICON - GAP - aside - GAP;
    let title = fonts.titles(14.0).wrap(&card.title, space, 1);
    if let Some(title) = title.first() {
        let place = at(PADDING + ICON + GAP, 0.0);
        canvas.write(
            fonts.titles(14.0 * s),
            title,
            place,
            TITLE * s,
            theme().text,
        );
    }
    let place = at(width - PADDING - aside, 0.0);
    let letters = fonts.numbers(ASIDE * s);
    canvas.write(letters, &card.aside, place, TITLE * s, theme().muted);
    for (i, line) in lines.iter().enumerate() {
        let place = at(PADDING, TITLE + PADDING + i as f32 * LINE);
        canvas.write(fonts.words(SIZE * s), line, place, LINE * s, theme().muted);
    }
    canvas
}

/// What is in the window while there is no video.
fn draw_start(words: bool, s: f32, fonts: &Fonts) -> Canvas {
    const LOGO: f32 = 200.0;
    const WIDTH: f32 = 320.0;
    const TITLE: f32 = 32.0;
    const LINE: f32 = 22.0;

    let height = LOGO + if words { TITLE + LINE } else { 0.0 };
    let (mut canvas, area) = start(s, WIDTH, height);
    let left = area.left + (WIDTH - LOGO) / 2.0 * s;
    canvas.logo(Area::new(left, area.top, LOGO * s, LOGO * s));
    if words {
        let mut middle = |letters: Letters<'_>, text: &str, y: f32, line: f32, colour| {
            let place = area.left + (WIDTH * s - letters.width(text)) / 2.0;
            canvas.write(letters, text, (place, area.top + y * s), line * s, colour);
        };
        middle(
            fonts.titles(22.0 * s),
            "Remote Client",
            LOGO,
            TITLE,
            theme().text,
        );
        let below = LOGO + TITLE;
        middle(
            fonts.words(13.0 * s),
            "Not connected",
            below,
            LINE,
            theme().muted,
        );
    }
    canvas
}

/// The logo is in the middle of the window, or above the card. `None` if there is no room.
fn logo_place(
    size: (u32, u32),
    card: Option<Place>,
    window: (u32, u32),
    scale: f32,
) -> Option<Place> {
    let (width, height) = (size.0 as f32, size.1 as f32);
    let margin = margin(scale);
    let x = ((window.0 as f32 - width) / 2.0).floor();
    let y = match card {
        // Both have a margin.
        Some([_, top, ..]) => top + 2.0 * margin - height,
        None => ((window.1 as f32 - height) / 2.0).floor(),
    };
    (x + margin >= 0.0 && y + margin >= 0.0).then_some([x, y, width, height])
}

/// A round light, with its middle at this place in pixels.
fn light(canvas: &mut Canvas, (x, y): (f32, f32), size: f32, tone: Option<Tone>) {
    let area = Area::new(x - size / 2.0, y - size / 2.0, size, size);
    let colour = tone.map_or(theme().dim, Tone::colour);
    canvas.fill(area, size / 2.0, |_, _| (colour, 1.0));
}

fn draw_pill(tone: Option<Tone>, parts: &[String], room: Room, fonts: &Fonts) -> Canvas {
    const HEIGHT: f32 = 28.0;
    const PADDING: f32 = 12.0;
    const LIGHT: f32 = 8.0;
    const GAP: f32 = 10.0;
    const SIZE: f32 = 12.0;

    let s = room.scale;
    let widths = parts
        .iter()
        .map(|part| fonts.numbers(SIZE).width(part) + GAP);
    let width = 2.0 * PADDING + LIGHT + widths.sum::<f32>();
    let (mut canvas, area) = start(s, width, HEIGHT);
    let radius = 6.0 * s;
    canvas.shadow(
        area,
        radius,
        (4.0 * s, 16.0 * s),
        BLACK,
        0.4 * theme().shade,
    );
    canvas.fill(area, radius, |_, _| (theme().panel, SOLID));
    canvas.border(area, radius, s.max(1.0), theme().border, 1.0);
    let place = |x: f32| area.left + x * s;
    let middle = area.top + HEIGHT / 2.0 * s;
    light(
        &mut canvas,
        (place(PADDING + LIGHT / 2.0), middle),
        LIGHT * s,
        tone,
    );
    let mut x = PADDING + LIGHT + GAP;
    for part in parts {
        let letters = fonts.numbers(SIZE * s);
        canvas.write(
            letters,
            part,
            (place(x), area.top),
            HEIGHT * s,
            theme().text,
        );
        x += fonts.numbers(SIZE).width(part) + GAP;
    }
    canvas
}

fn draw_stats(stats: &Stats, room: Room, fonts: &Fonts) -> Canvas {
    const WIDTH: f32 = 300.0;
    const TITLE: f32 = 42.0;
    const PADDING: f32 = 16.0;
    const LINE: f32 = 20.0;
    const GAP: f32 = 10.0;
    const LIGHT: f32 = 8.0;
    const SIZE: f32 = 12.0;
    const SMALL: f32 = 11.0;
    const LABEL: f32 = 10.0;

    let Stats::Full {
        tone,
        title,
        labels,
        line,
        rows,
        facts,
    } = stats
    else {
        return Canvas::new(1, 1);
    };
    let s = room.scale;
    let width = room.at_most(WIDTH);
    // The line about the video and the names of the columns share one line.
    let lines = 1 + rows.len() + facts.len();
    let height = TITLE + 4.0 * GAP + lines as f32 * LINE;
    let (mut canvas, area) = start(s, width, height);
    let radius = 8.0 * s;
    canvas.shadow(
        area,
        radius,
        (8.0 * s, 30.0 * s),
        BLACK,
        0.5 * theme().shade,
    );
    let thick = s.max(1.0).round();
    let below_title = area.top + (TITLE * s).round();
    let table = TITLE + GAP;
    let after_table = table + (1 + rows.len()) as f32 * LINE + GAP;
    let below_table = area.top + (after_table * s).round();
    let inside = |y: f32, line: f32| y >= line - thick && y < line;
    canvas.fill(area, radius, |_, y| {
        let colour = if inside(y, below_title) || inside(y, below_table) {
            theme().border
        } else if y < below_title {
            theme().header
        } else {
            theme().panel
        };
        (colour, SOLID)
    });
    canvas.border(area, radius, s.max(1.0), theme().border, 1.0);
    let at = |x: f32, y: f32| (area.left + x * s, area.top + y * s);

    light(
        &mut canvas,
        at(PADDING + LIGHT / 2.0, TITLE / 2.0),
        LIGHT * s,
        *tone,
    );
    // The labels are at the right, like those for protocols in Remote.
    let mut right = width - PADDING;
    for label in labels.iter().rev() {
        let wide = fonts.titles(LABEL).width(label) + 10.0;
        let (left, top) = at(right - wide, (TITLE - 18.0) / 2.0);
        let tag = Area::new(
            left.round(),
            top.round(),
            (wide * s).round(),
            (18.0 * s).round(),
        );
        canvas.fill(tag, 3.0 * s, |_, _| (theme().active, 1.0));
        canvas.border(tag, 3.0 * s, s.max(1.0), theme().border, 1.0);
        let place = (left.round() + 5.0 * s, top.round());
        canvas.write(
            fonts.titles(LABEL * s),
            label,
            place,
            18.0 * s,
            theme().blue,
        );
        right -= wide + 6.0;
    }
    let left = PADDING + LIGHT + GAP;
    let title = fonts.titles(13.0).wrap(title, right - left, 1);
    if let Some(title) = title.first() {
        canvas.write(
            fonts.titles(13.0 * s),
            title,
            at(left, 0.0),
            TITLE * s,
            theme().text,
        );
    }

    // The right ends of both columns, before the lights.
    let last = width - PADDING - LIGHT - GAP;
    let first = last - 66.0;
    let ends = |text: &str, end: f32, size: f32| end - fonts.numbers(size).width(text);
    canvas.write(
        fonts.words(SMALL * s),
        line,
        at(PADDING, table),
        LINE * s,
        theme().muted,
    );
    for (text, end) in [("typical", first), ("95%", last)] {
        let place = at(ends(text, end, SMALL), table);
        canvas.write(fonts.numbers(SMALL * s), text, place, LINE * s, theme().dim);
    }
    for (i, row) in rows.iter().enumerate() {
        let y = table + (i + 1) as f32 * LINE;
        let (letters, colour) = if row.strong {
            (fonts.titles(SIZE * s), theme().text)
        } else {
            (fonts.words(SIZE * s), theme().muted)
        };
        canvas.write(letters, row.name, at(PADDING, y), LINE * s, colour);
        for (text, end) in [(&row.typical, first), (&row.most, last)] {
            let place = at(ends(text, end, SIZE), y);
            canvas.write(fonts.numbers(SIZE * s), text, place, LINE * s, theme().text);
        }
        let place = at(width - PADDING - LIGHT / 2.0, y + LINE / 2.0);
        light(&mut canvas, place, LIGHT * s, row.tone);
    }
    for (i, (name, value)) in facts.iter().enumerate() {
        let y = after_table + GAP + i as f32 * LINE;
        canvas.write(
            fonts.words(SIZE * s),
            name,
            at(PADDING, y),
            LINE * s,
            theme().muted,
        );
        let place = at(ends(value, width - PADDING, SIZE), y);
        canvas.write(
            fonts.numbers(SIZE * s),
            value,
            place,
            LINE * s,
            theme().text,
        );
    }
    canvas
}

/// A place in the window: x, y, width and height.
pub type Place = [f32; 4];

/// Where the overlay, the card and the messages go, whose drawings have these sizes, in
/// this order. Messages slide in from above, below the toolbar if it is there. Everything
/// gets smaller only if the window is too small.
fn arrange(
    [stats, card]: [Option<(u32, u32)>; 2],
    toasts: &[((u32, u32), f32)],
    window: (u32, u32),
    scale: f32,
    bar: Option<Place>,
) -> Vec<Place> {
    const TOP: f32 = 20.0;
    const GAP: f32 = 8.0;
    const SLIDE: f32 = 12.0;
    let (right, bottom) = (window.0 as f32, window.1 as f32);
    let margin = margin(scale);
    let fit = |(width, height): (u32, u32)| {
        let (width, height) = (width as f32, height as f32);
        // The shadow may be cut off.
        let inside = |length: f32| (length - 2.0 * margin).max(1.0);
        let small = (right / inside(width)).min(bottom / inside(height));
        let small = small.min(1.0);
        (width * small, height * small, margin * small)
    };
    let stats = stats.map(|size| {
        let (width, height, margin) = fit(size);
        let x = right - width + margin - EDGE * scale;
        [x.floor(), (TOP * scale - margin).floor(), width, height]
    });
    let card = card.map(|size| {
        let (width, height, _) = fit(size);
        let middle = |all: f32, length: f32| ((all - length) / 2.0).floor();
        [middle(right, width), middle(bottom, height), width, height]
    });
    let mut top = TOP * scale;
    if let Some([x, y, width, height]) = bar {
        let middle = right / 2.0;
        let half = TOAST_WIDTH / 2.0 * scale;
        let beside = x > middle + half || x + width < middle - half;
        // About as high as one message.
        if !beside && y < top + 48.0 * scale {
            top = top.max(y + height + GAP * scale);
        }
    }
    let toasts = toasts.iter().map(|(size, visible)| {
        let (width, height, margin) = fit(*size);
        let mut y = top - margin - SLIDE * scale * (1.0 - visible);
        if *visible >= 1.0 {
            y = y.floor();
        }
        // The next one moves up while this one leaves.
        top += (height - 2.0 * margin + GAP * scale) * visible;
        [((right - width) / 2.0).floor(), y, width, height]
    });
    stats.into_iter().chain(card).chain(toasts).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::Tool;

    fn toast(text: &str) -> Piece {
        Piece::Toast(Toast {
            tone: Tone::Info,
            keys: &["Ctrl", "F"],
            text: text.into(),
        })
    }

    fn card(text: &str) -> Piece {
        Piece::Card(Card {
            kind: Kind::Waiting { step: 200 },
            title: text.into(),
            text: text.into(),
            aside: "5 s".into(),
        })
    }

    fn pill(text: &str) -> Piece {
        let part = text.chars().take(15).collect::<String>();
        Piece::Stats(Stats::Small {
            tone: None,
            parts: [part.clone(), part.clone(), part],
        })
    }

    fn stats(text: &str) -> Piece {
        let row = Row {
            name: "Decode",
            typical: "1.0 ms".into(),
            most: "1.0 ms".into(),
            tone: Some(Tone::Danger),
            strong: true,
        };
        Piece::Stats(Stats::Full {
            tone: None,
            title: text.into(),
            labels: vec!["HEVC".into(), "SOFTWARE".into()],
            line: "1920x1080 at 60 Hz".into(),
            rows: vec![row],
            facts: vec![("Lost", "1".into())],
        })
    }

    #[test]
    fn a_message_has_the_size_it_has_in_remote() {
        let fonts = Fonts::new();
        for scale in [1.0, 1.5, 2.0] {
            let room = Room::new((1920, 1080), scale);
            let (_, height) = draw(&toast("Hello"), room, &fonts).size();
            assert_eq!(height as f32 - 2.0 * margin(scale), 40.0 * scale);
        }
    }

    #[test]
    fn strange_text_and_windows_do_no_harm() {
        let fonts = Fonts::new();
        let long = "x".repeat(100_000);
        for text in ["", "\u{1F600}\u{7}\t\u{202E}æøå", "\n\n\n", &long] {
            for window in [(0, 0), (1920, 1080)] {
                for scale in [f32::NAN, -1.0, 1.25, 1e9] {
                    let room = Room::new(window, scale);
                    for piece in [toast(text), card(text), pill(text), stats(text)] {
                        let canvas = draw(&piece, room, &fonts);
                        let (width, height) = canvas.size();
                        assert_eq!(canvas.bytes().len(), (width * height * 4) as usize);
                        assert!(width < 4000 && height < 4000, "{width}x{height}");
                    }
                }
            }
        }
    }

    /// `FLOW_PICTURES` names a folder for the pictures, to look at them.
    #[test]
    fn everything_can_be_drawn_in_both_themes() {
        let fonts = Fonts::new();
        let item = |text: &str, on| Item {
            text: text.into(),
            aside: "1920x1080".into(),
            on,
            line: !on,
        };
        for light in [false, true] {
            set_light(light);
            let face = Face {
                small: false,
                tools: vec![
                    (Tool::Release, false),
                    (Tool::Mute, true),
                    (Tool::Stats, false),
                    (Tool::Disconnect, false),
                ],
                over: Some(Spot::Tool(Tool::Stats)),
            };
            for (name, piece) in [
                ("toast", toast("The host has been locked")),
                ("card", card("The host sends 1920x1080 at 60 Hz")),
                ("pill", pill("12 ms")),
                ("stats", stats("viggen")),
                ("bar", Piece::Bar(face)),
                (
                    "menu",
                    Piece::Menu(vec![item("Window", true), item("Monitor", false)], Some(1)),
                ),
            ] {
                let canvas = draw(&piece, Room::new((1920, 1080), 2.0), &fonts);
                let (width, height) = canvas.size();
                assert_eq!(canvas.bytes().len(), (width * height * 4) as usize);
                if let Some(folder) = std::env::var_os("FLOW_PICTURES") {
                    let header = format!(
                        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
                    );
                    let picture = [header.as_bytes(), &canvas.bytes()].concat();
                    let name = format!("{name}-{}.pam", if light { "light" } else { "dark" });
                    std::fs::write(std::path::Path::new(&folder).join(name), picture).unwrap();
                }
            }
        }
    }

    #[test]
    fn only_what_is_new_is_drawn() {
        let mut artist = Artist::new().unwrap();
        let toast = |text: &str| Toast {
            tone: Tone::Danger,
            keys: &[],
            text: text.into(),
        };
        let mut paint = |texts: &[&str], part, window| {
            let toasts = texts.iter().map(|text| (toast(text), part));
            let notice = Notice {
                logo: false,
                stats: None,
                card: None,
                toasts: toasts.collect(),
                bar: None,
            };
            artist.paint(notice, window, 1.0)
        };
        let same = |a: &Layer, b: &Layer| Arc::ptr_eq(&a.drawing, &b.drawing);
        let first = paint(&["a", "b"], 0.5, (1920, 1080));
        let second = paint(&["b", "c"], 1.0, (2560, 1440));
        assert!(first.is_moving() && !second.is_moving());
        assert!(same(&first.0[1], &second.0[0]));
        assert!(!same(&first.0[0], &second.0[1]));
        // A narrow window needs other lines.
        let narrow = paint(&["b"], 1.0, (300, 1440));
        assert!(!same(&second.0[0], &narrow.0[0]));
        let many = paint(&["1", "2", "3", "4", "5"], 1.0, (1920, 1080));
        assert_eq!(many.0.len(), TOASTS);
    }

    #[test]
    fn the_logo_never_covers_the_card() {
        let mut artist = Artist::new().unwrap();
        let mut places = |card: bool, window| {
            let card = card.then(|| Card {
                kind: Kind::Ended,
                title: "The end".into(),
                text: "Nothing\n\nmore".into(),
                aside: String::new(),
            });
            let notice = Notice {
                logo: true,
                card,
                ..Notice::default()
            };
            let layers = artist.paint(notice, window, 1.0).0;
            layers.iter().map(|layer| layer.place).collect::<Vec<_>>()
        };
        let [logo, card] = places(true, (1280, 720))[..] else {
            panic!("the logo or the card is missing");
        };
        assert!(logo[1] + logo[3] - 80.0 <= card[1]);
        assert_eq!(places(false, (1280, 720)).len(), 1);
        // The card is more important if there is no room for both.
        assert_eq!(places(true, (640, 360)).len(), 1);
    }

    #[test]
    fn messages_are_at_the_top_and_move_up() {
        let size = (480, 120);
        let window = (1920, 1080);
        let others = [Some((380, 330)), Some((480, 280))];
        let all = arrange(others, &[(size, 1.0), (size, 1.0)], window, 1.0, None);
        // The overlay is 300 wide, and 16 from the right.
        assert_eq!(all[0], [1564.0, -20.0, 380.0, 330.0]);
        assert_eq!(all[1], [720.0, 400.0, 480.0, 280.0]);
        let toasts = &all[2..];
        // 20 below the edge, without the margin for the shadow. 40 high, and 8 between.
        assert_eq!(toasts[0], [720.0, -20.0, 480.0, 120.0]);
        assert_eq!(toasts[1][1], 28.0);
        let half = arrange([None; 2], &[(size, 0.5), (size, 1.0)], window, 1.0, None);
        assert_eq!((half[0][1], half[1][1]), (-26.0, 4.0));
        let small = arrange([None; 2], &[(size, 1.0)], (200, 1080), 1.0, None);
        assert_eq!(small[0][2], 240.0);
        // The toolbar pushes them down only where it is in the way.
        let first = |bar| arrange([None; 2], &[(size, 1.0)], window, 1.0, Some(bar))[0][1];
        assert_eq!(first([800.0, 8.0, 300.0, 36.0]), 52.0 - 40.0);
        assert_eq!(first([8.0, 8.0, 300.0, 36.0]), -20.0);
        assert_eq!(first([800.0, 700.0, 300.0, 36.0]), -20.0);
    }
}
