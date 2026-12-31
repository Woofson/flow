//! The toolbar, which looks like the one of Remote: where its buttons are, and how they
//! are drawn. What they do is decided elsewhere.

use flow_draw::{
    canvas::{Area, Canvas, Fonts, Stroke},
    pen::{BACK, GEAR},
    theme::{BLACK, theme},
};

use crate::look::{Place, SOLID, start};

/// The bar, in units of the design.
const HEIGHT: f32 = 36.0;
const BUTTON: f32 = 26.0;
const GAP: f32 = 4.0;
/// The dots at the left, which look as if they can be held.
const GRIP: f32 = 16.0;
const BEFORE_GRIP: f32 = 8.0;
const AFTER_GRIP: f32 = 6.0;
const END: f32 = 10.0;
/// The round button.
const ROUND: f32 = 40.0;
/// Between the bar and the edges of the window.
const EDGE: f32 = 8.0;
/// Between the bar and the words about a button.
const TIP_GAP: f32 = 6.0;
const TIP_HEIGHT: f32 = 26.0;

/// The menu of a button.
const MENU: f32 = 230.0;
const LINE: f32 = 24.0;
const MENU_EDGE: f32 = 5.0;

/// The buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// On while this computer has the mouse and keyboard.
    Release,
    GameMouse,
    /// Opens the menu with keys that do not reach the host in the usual way.
    Keys,
    /// On while the sound is off, like the others when something is not as usual.
    Mute,
    Stats,
    /// Opens the menu with the sizes of the host's screen.
    Size,
    FullScreen,
    /// Opens the window with the settings.
    Settings,
    Shrink,
    Hide,
    Disconnect,
    /// Without a connection: closes the window, and shows the machines again.
    Back,
    /// Closes the window, while there is no connection.
    Quit,
}

/// A part of the toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// The bar where no button is, and the dots.
    Grip,
    Tool(Tool),
    /// All of the round button.
    Logo,
    /// A line of the open menu, counted from the top.
    Item(usize),
    /// The menu where no line is.
    Menu,
}

/// A line of a menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    /// Smaller, at the right.
    pub aside: String,
    /// This one counts now.
    pub on: bool,
    /// Separated from the lines above.
    pub line: bool,
}

/// What the toolbar looks like, wherever it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Face {
    /// Only a round button with the logo.
    pub small: bool,
    /// From left to right, and which ones are on.
    pub tools: Vec<(Tool, bool)>,
    /// Where the mouse is.
    pub over: Option<Spot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub face: Face,
    /// From 0 at the left and top to 1 at the right and bottom, so that it is inside of
    /// every window.
    pub at: [f32; 2],
    /// From 0 to 1.
    pub visible: f32,
    /// The user moves it.
    pub dragged: bool,
    /// The open menu, or empty.
    pub menu: Vec<Item>,
    /// The button that the menu belongs to.
    pub opened: Tool,
}

impl Face {
    /// Width and height in units.
    fn size(&self) -> (f32, f32) {
        if self.small {
            return (ROUND, ROUND);
        }
        let tools = self.tools.len() as f32 * (BUTTON + GAP) - GAP;
        (self.first() + tools.max(0.0) + END, HEIGHT)
    }

    /// Where the first button begins.
    fn first(&self) -> f32 {
        BEFORE_GRIP + GRIP + AFTER_GRIP
    }

    /// The left edges of the buttons, in units.
    fn places(&self) -> impl Iterator<Item = (Tool, bool, f32)> {
        let lefts = (0..).map(|i: u16| self.first() + f32::from(i) * (BUTTON + GAP));
        let tools = self.tools.iter().zip(lefts);
        tools.map(|((tool, on), left)| (*tool, *on, left))
    }
}

impl Bar {
    /// Pixels for each unit. Smaller than `scale` if the window is too small.
    pub(crate) fn unit(&self, window: (u32, u32), scale: f32) -> f32 {
        let (width, height) = self.face.size();
        let fits = |all: u32, length: f32| all as f32 / (length + 2.0 * EDGE);
        let most = fits(window.0, width).min(fits(window.1, height));
        crate::look::sane(scale).min(most).max(0.1)
    }

    /// Where it is in the window, in pixels.
    pub fn place(&self, window: (u32, u32), scale: f32) -> Place {
        let unit = self.unit(window, scale);
        let (width, height) = self.face.size();
        let (width, height) = ((width * unit).ceil(), (height * unit).ceil());
        let start = |all: u32, length: f32, part: f32| {
            let edge = EDGE * unit;
            let free = (all as f32 - length - 2.0 * edge).max(0.0);
            (edge + free * part.clamp(0.0, 1.0)).floor()
        };
        let left = start(window.0, width, self.at[0]);
        let top = start(window.1, height, self.at[1]);
        [left, top, width, height]
    }

    /// Moves its corner to this pixel, or as near as possible.
    pub fn move_to(&mut self, (x, y): (f32, f32), window: (u32, u32), scale: f32) {
        let edge = EDGE * self.unit(window, scale);
        let [_, _, width, height] = self.place(window, scale);
        let part = |at: f32, all: u32, length: f32, before: f32| {
            let free = all as f32 - length - 2.0 * edge;
            // Without room, it stays where it was before the window became small.
            if free < 1.0 {
                before
            } else {
                ((at - edge) / free).clamp(0.0, 1.0)
            }
        };
        self.at = [
            part(x, window.0, width, self.at[0]),
            part(y, window.1, height, self.at[1]),
        ];
    }

    /// What is at this pixel of the window.
    pub fn spot(&self, (x, y): (f32, f32), window: (u32, u32), scale: f32) -> Option<Spot> {
        if let Some(([left, top, width, height], unit)) = self.menu_place(window, scale) {
            let (x, y) = (x - left, y - top);
            if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
                let line = ((y / unit - MENU_EDGE) / LINE).floor();
                let known = (0.0..self.menu.len() as f32).contains(&line);
                return Some(if known {
                    Spot::Item(line as usize)
                } else {
                    Spot::Menu
                });
            }
        }
        let [left, top, width, height] = self.place(window, scale);
        let (x, y) = (x - left, y - top);
        if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
            return None;
        }
        if self.face.small {
            return Some(Spot::Logo);
        }
        // Above and below a button counts too: nobody aims that well.
        let x = x / self.unit(window, scale);
        let tool = self
            .face
            .places()
            .find(|(_, _, left)| (*left..left + BUTTON).contains(&x));
        Some(tool.map_or(Spot::Grip, |(tool, ..)| Spot::Tool(tool)))
    }

    /// Where the open menu is, in pixels, and the pixels for each of its units: below its
    /// button, or above it if there is more room.
    pub(crate) fn menu_place(&self, window: (u32, u32), scale: f32) -> Option<(Place, f32)> {
        let shown = |(tool, ..): &(Tool, bool, f32)| *tool == self.opened;
        let (.., button) = self.face.places().find(shown)?;
        if self.menu.is_empty() || self.face.small {
            return None;
        }
        let [left, top, _, height] = self.place(window, scale);
        let unit = self.unit(window, scale);
        let middle = left + (button + BUTTON / 2.0) * unit;
        let lines = self.menu.len() as f32 * LINE + 2.0 * MENU_EDGE;
        let fits = |all: u32, length: f32| all as f32 / (length + 2.0 * EDGE);
        let unit = unit.min(fits(window.0, MENU)).min(fits(window.1, lines));
        let unit = unit.max(0.1);
        let (wide, high) = ((MENU * unit).ceil(), (lines * unit).ceil());
        let (edge, gap) = (EDGE * unit, TIP_GAP * unit);
        let inside = |at: f32, all: u32, length: f32| {
            let most = (all as f32 - length - edge).max(0.0);
            at.min(most).max(edge.min(most)).floor()
        };
        let below = top + height + gap;
        let above = top - gap - high;
        let fits_below = below + high + edge <= window.1 as f32;
        let y = if fits_below || above < edge {
            below
        } else {
            above
        };
        let x = inside(middle - wide / 2.0, window.0, wide);
        Some(([x, inside(y, window.1, high), wide, high], unit))
    }

    /// What to say about the part with the mouse.
    pub(crate) fn tip(&self) -> Option<Tip> {
        let quiet = self.dragged || !self.menu.is_empty();
        let spot = self.face.over.filter(|_| !quiet)?;
        let on = |tool| self.face.tools.contains(&(tool, true));
        let (text, keys) = match spot {
            Spot::Grip => (
                "Drag to move, double-click to shrink, middle-click to centre",
                "",
            ),
            Spot::Logo => (
                "Click for the toolbar, drag to move, middle-click to centre",
                "",
            ),
            Spot::Item(_) | Spot::Menu => return None,
            Spot::Tool(tool) => match (tool, on(tool)) {
                (Tool::Release, false) => ("Give the mouse and keyboard back", "Ctrl+Alt+Shift+Z"),
                (Tool::Release, true) => ("Use the host's mouse and keyboard", ""),
                (Tool::GameMouse, false) => ("Game mouse", "Ctrl+Alt+Shift+M"),
                (Tool::GameMouse, true) => ("Normal mouse", "Ctrl+Alt+Shift+M"),
                (Tool::Keys, _) => ("Lock, Ctrl+Alt+Del and more", ""),
                (Tool::Mute, false) => ("Sound off", ""),
                (Tool::Mute, true) => ("Sound on", ""),
                (Tool::Stats, _) => ("Metrics", "Ctrl+Alt+Shift+S"),
                (Tool::Size, _) => ("Size of the host's screen", ""),
                (Tool::FullScreen, false) => ("Full screen", "Ctrl+Alt+Shift+F"),
                (Tool::FullScreen, true) => ("Leave full screen", "Ctrl+Alt+Shift+F"),
                (Tool::Settings, _) => ("Settings", ""),
                (Tool::Shrink, _) => ("Shrink to a button", ""),
                (Tool::Hide, _) => ("Hide the toolbar", "Ctrl+Alt+Shift+T"),
                (Tool::Disconnect, _) => ("Disconnect", ""),
                (Tool::Back, _) => ("Back to Machines", ""),
                (Tool::Quit, _) => ("Close Remote Client", ""),
            },
        };
        Some(Tip { text, keys })
    }

    /// Where the words about a button go, whose drawing has this size and margin: below
    /// the button, or above it at the bottom of the window.
    pub(crate) fn tip_place(
        &self,
        size: (u32, u32),
        margin: f32,
        window: (u32, u32),
        scale: f32,
    ) -> Place {
        let unit = self.unit(window, scale);
        let [left, top, width, height] = self.place(window, scale);
        let middle = match self.face.over {
            Some(Spot::Tool(over)) => {
                let mut places = self.face.places();
                let place = places.find(|(tool, ..)| *tool == over);
                place.map_or(width / 2.0, |(.., x)| (x + BUTTON / 2.0) * unit)
            }
            Some(Spot::Grip) => (BEFORE_GRIP + GRIP / 2.0) * unit,
            _ => width / 2.0,
        };
        let (wide, high) = (size.0 as f32, size.1 as f32);
        let (inner, low) = (wide - 2.0 * margin, high - 2.0 * margin);
        let edge = EDGE * unit;
        let most = (window.0 as f32 - inner - edge).max(edge);
        let x = (left + middle - inner / 2.0).clamp(edge, most);
        let below = top + height + TIP_GAP * unit;
        let y = if below + low > window.1 as f32 {
            top - TIP_GAP * unit - low
        } else {
            below
        };
        [(x - margin).floor(), (y - margin).floor(), wide, high]
    }
}

/// Words about a part of the toolbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tip {
    text: &'static str,
    keys: &'static str,
}

impl Tool {
    /// Icons of Lucide, with straight lines instead of curves.
    fn icon(self, on: bool) -> &'static [Stroke] {
        use Stroke::{Line, Ring};
        match (self, on) {
            // mouse-pointer-2
            (Self::Release, _) => &[
                Line([4.0, 4.0, 20.8, 10.9]),
                Line([20.8, 10.9, 13.6, 13.6]),
                Line([13.6, 13.6, 10.9, 20.8]),
                Line([10.9, 20.8, 4.0, 4.0]),
            ],
            // crosshair
            (Self::GameMouse, _) => &[
                Ring([12.0, 12.0, 10.0]),
                Line([22.0, 12.0, 18.0, 12.0]),
                Line([6.0, 12.0, 2.0, 12.0]),
                Line([12.0, 6.0, 12.0, 2.0]),
                Line([12.0, 22.0, 12.0, 18.0]),
            ],
            // keyboard
            (Self::Keys, _) => &[
                Line([2.0, 5.0, 22.0, 5.0]),
                Line([22.0, 5.0, 22.0, 19.0]),
                Line([22.0, 19.0, 2.0, 19.0]),
                Line([2.0, 19.0, 2.0, 5.0]),
                Line([6.5, 10.0, 7.0, 10.0]),
                Line([11.75, 10.0, 12.25, 10.0]),
                Line([17.0, 10.0, 17.5, 10.0]),
                Line([7.5, 14.5, 16.5, 14.5]),
            ],
            // volume-2
            (Self::Mute, false) => &[
                Line([11.0, 4.5, 6.5, 8.5]),
                Line([6.5, 8.5, 2.0, 8.5]),
                Line([2.0, 8.5, 2.0, 15.5]),
                Line([2.0, 15.5, 6.5, 15.5]),
                Line([6.5, 15.5, 11.0, 19.5]),
                Line([11.0, 19.5, 11.0, 4.5]),
                Line([15.7, 9.0, 17.0, 12.0]),
                Line([17.0, 12.0, 15.7, 15.0]),
                Line([19.2, 5.8, 21.8, 10.0]),
                Line([21.8, 10.0, 21.8, 14.0]),
                Line([21.8, 14.0, 19.2, 18.2]),
            ],
            // volume-x
            (Self::Mute, true) => &[
                Line([11.0, 4.5, 6.5, 8.5]),
                Line([6.5, 8.5, 2.0, 8.5]),
                Line([2.0, 8.5, 2.0, 15.5]),
                Line([2.0, 15.5, 6.5, 15.5]),
                Line([6.5, 15.5, 11.0, 19.5]),
                Line([11.0, 19.5, 11.0, 4.5]),
                Line([22.0, 9.0, 16.0, 15.0]),
                Line([16.0, 9.0, 22.0, 15.0]),
            ],
            // activity
            (Self::Stats, _) => &[
                Line([22.0, 12.0, 18.0, 12.0]),
                Line([18.0, 12.0, 15.0, 21.0]),
                Line([15.0, 21.0, 9.0, 3.0]),
                Line([9.0, 3.0, 6.0, 12.0]),
                Line([6.0, 12.0, 2.0, 12.0]),
            ],
            // monitor
            (Self::Size, _) => &[
                Line([3.0, 3.0, 21.0, 3.0]),
                Line([21.0, 3.0, 21.0, 17.0]),
                Line([21.0, 17.0, 3.0, 17.0]),
                Line([3.0, 17.0, 3.0, 3.0]),
                Line([8.0, 21.0, 16.0, 21.0]),
                Line([12.0, 17.0, 12.0, 21.0]),
            ],
            // maximize
            (Self::FullScreen, false) => &[
                Line([3.0, 8.0, 3.0, 3.0]),
                Line([3.0, 3.0, 8.0, 3.0]),
                Line([16.0, 3.0, 21.0, 3.0]),
                Line([21.0, 3.0, 21.0, 8.0]),
                Line([21.0, 16.0, 21.0, 21.0]),
                Line([21.0, 21.0, 16.0, 21.0]),
                Line([8.0, 21.0, 3.0, 21.0]),
                Line([3.0, 21.0, 3.0, 16.0]),
            ],
            // minimize
            (Self::FullScreen, true) => &[
                Line([8.0, 3.0, 8.0, 8.0]),
                Line([8.0, 8.0, 3.0, 8.0]),
                Line([21.0, 8.0, 16.0, 8.0]),
                Line([16.0, 8.0, 16.0, 3.0]),
                Line([16.0, 21.0, 16.0, 16.0]),
                Line([16.0, 16.0, 21.0, 16.0]),
                Line([3.0, 16.0, 8.0, 16.0]),
                Line([8.0, 16.0, 8.0, 21.0]),
            ],
            (Self::Settings, _) => &GEAR,
            // minimize-2
            (Self::Shrink, _) => &[
                Line([4.0, 14.0, 10.0, 14.0]),
                Line([10.0, 14.0, 10.0, 20.0]),
                Line([20.0, 10.0, 14.0, 10.0]),
                Line([14.0, 10.0, 14.0, 4.0]),
                Line([14.0, 10.0, 21.0, 3.0]),
                Line([3.0, 21.0, 10.0, 14.0]),
            ],
            // eye-off
            (Self::Hide, _) => &[
                Line([2.0, 12.0, 6.0, 7.0]),
                Line([6.0, 7.0, 12.0, 5.0]),
                Line([12.0, 5.0, 18.0, 7.0]),
                Line([18.0, 7.0, 22.0, 12.0]),
                Line([22.0, 12.0, 18.0, 17.0]),
                Line([18.0, 17.0, 12.0, 19.0]),
                Line([12.0, 19.0, 6.0, 17.0]),
                Line([6.0, 17.0, 2.0, 12.0]),
                Ring([12.0, 12.0, 3.0]),
                Line([3.0, 3.0, 21.0, 21.0]),
            ],
            (Self::Back, _) => &BACK,
            // unplug
            (Self::Disconnect, _) => &[
                Line([19.0, 5.0, 22.0, 2.0]),
                Line([2.0, 22.0, 5.0, 19.0]),
                Line([12.0, 18.0, 6.0, 12.0]),
                Line([6.0, 12.0, 3.7, 14.3]),
                Line([3.7, 14.3, 3.0, 16.0]),
                Line([3.0, 16.0, 3.7, 17.7]),
                Line([3.7, 17.7, 6.3, 20.3]),
                Line([6.3, 20.3, 8.0, 21.0]),
                Line([8.0, 21.0, 9.7, 20.3]),
                Line([9.7, 20.3, 12.0, 18.0]),
                Line([7.5, 13.5, 10.0, 11.0]),
                Line([10.5, 16.5, 13.0, 14.0]),
                Line([12.0, 6.0, 18.0, 12.0]),
                Line([18.0, 12.0, 20.3, 9.7]),
                Line([20.3, 9.7, 21.0, 8.0]),
                Line([21.0, 8.0, 20.3, 6.3]),
                Line([20.3, 6.3, 17.7, 3.7]),
                Line([17.7, 3.7, 16.0, 3.0]),
                Line([16.0, 3.0, 14.3, 3.7]),
                Line([14.3, 3.7, 12.0, 6.0]),
            ],
            // x
            (Self::Quit, _) => &[Line([18.0, 6.0, 6.0, 18.0]), Line([6.0, 6.0, 18.0, 18.0])],
        }
    }
}

pub(crate) fn draw_bar(face: &Face, s: f32) -> Canvas {
    let (width, height) = face.size();
    let (mut canvas, area) = start(s, width, height);
    let radius = height / 2.0 * s;
    let near = face.over.is_some();
    let [shade, glow, edge] = if near {
        [0.75, 0.22, 0.6]
    } else {
        [0.6, 0.12, 0.32]
    };
    canvas.shadow(
        area,
        radius,
        (8.0 * s, 30.0 * s),
        BLACK,
        shade * theme().shade,
    );
    canvas.shadow(area, radius, (0.0, 16.0 * s), theme().amber, glow);
    canvas.fill(area, radius, |_, _| (theme().void, SOLID));
    canvas.border(area, radius, s.max(1.0), theme().amber, edge);
    if face.small {
        let size = 26.0 * s;
        let inset = (ROUND * s - size) / 2.0;
        let place = Area::new(area.left + inset, area.top + inset, size, size);
        canvas.logo(place);
        return canvas;
    }

    let held = matches!(face.over, Some(Spot::Grip));
    for x in [-3.0, 3.0] {
        for y in [-6.0, 0.0, 6.0] {
            let size = 3.0 * s;
            let left = area.left + (BEFORE_GRIP + GRIP / 2.0 + x) * s - size / 2.0;
            let top = area.top + (HEIGHT / 2.0 + y) * s - size / 2.0;
            let colour = if held { theme().text } else { theme().muted };
            let dot = Area::new(left, top, size, size);
            canvas.fill(dot, size / 2.0, |_, _| (colour, 1.0));
        }
    }
    for (tool, on, left) in face.places() {
        let over = face.over == Some(Spot::Tool(tool));
        let left = (area.left + left * s).round();
        let top = (area.top + (HEIGHT - BUTTON) / 2.0 * s).round();
        let size = (BUTTON * s).round();
        let button = Area::new(left, top, size, size);
        let (inside, edge, icon) = match (tool, over, on) {
            (Tool::Disconnect | Tool::Quit, true, _) => (theme().red, theme().red, theme().red),
            (_, true, on) => (
                theme().active,
                theme().amber,
                if on { theme().amber } else { theme().text },
            ),
            (_, false, true) => (theme().amber, theme().amber, theme().amber),
            (_, false, false) => (theme().panel, theme().border, theme().muted),
        };
        let radius = 6.0 * s;
        canvas.fill(button, radius, |_, _| (theme().panel, 1.0));
        let tinted = inside == theme().amber || inside == theme().red;
        canvas.fill(button, radius, |_, _| {
            (inside, if tinted { 0.18 } else { 1.0 })
        });
        canvas.border(
            button,
            radius,
            s.max(1.0),
            edge,
            if tinted { 0.5 } else { 1.0 },
        );
        let inset = (size - 14.0 * s) / 2.0;
        let strokes = tool.icon(on).iter().map(|stroke| (*stroke, 1.0));
        canvas.icon((left + inset, top + inset), 14.0 * s, 2.2, icon, strokes);
    }
    canvas
}

/// `over` is the line with the mouse.
pub(crate) fn draw_menu(items: &[Item], over: Option<usize>, s: f32, fonts: &Fonts) -> Canvas {
    const SIZE: f32 = 12.0;
    const ASIDE: f32 = 10.5;
    /// For the mark of what counts now.
    const MARK: f32 = 26.0;
    const PADDING: f32 = 10.0;

    let (mut canvas, area) = start(s, MENU, items.len() as f32 * LINE + 2.0 * MENU_EDGE);
    let radius = 8.0 * s;
    canvas.shadow(
        area,
        radius,
        (8.0 * s, 24.0 * s),
        BLACK,
        0.6 * theme().shade,
    );
    canvas.fill(area, radius, |_, _| (theme().panel, 1.0));
    canvas.border(area, radius, s.max(1.0), theme().border, 1.0);
    let at = |x: f32, y: f32| (area.left + x * s, area.top + y * s);
    for (i, item) in items.iter().enumerate() {
        let top = MENU_EDGE + i as f32 * LINE;
        if over == Some(i) {
            let (left, top) = at(MENU_EDGE, top);
            let width = (MENU - 2.0 * MENU_EDGE) * s;
            let line = Area::new(left, top, width, LINE * s);
            canvas.fill(line, 5.0 * s, |_, _| (theme().active, 1.0));
        }
        if item.line {
            let (left, top) = at(PADDING, top);
            let thick = s.max(1.0).round();
            let line = Area::new(left, top.round(), (MENU - 2.0 * PADDING) * s, thick);
            canvas.fill(line, 0.0, |_, _| (theme().border, 1.0));
        }
        let colour = if item.on { theme().amber } else { theme().text };
        if item.on {
            let check = [
                Stroke::Line([5.0, 12.5, 10.0, 17.5]),
                Stroke::Line([10.0, 17.5, 19.0, 7.0]),
            ];
            let place = at(PADDING, top + (LINE - 12.0) / 2.0);
            let strokes = check.iter().map(|stroke| (*stroke, 1.0));
            canvas.icon(place, 12.0 * s, 2.6, theme().amber, strokes);
        }
        let words = fonts.words(SIZE * s);
        canvas.write(words, &item.text, at(MARK, top), LINE * s, colour);
        let small = fonts.words(ASIDE * s);
        let left = MENU - PADDING - small.width(&item.aside) / s;
        canvas.write(small, &item.aside, at(left, top), LINE * s, theme().muted);
    }
    canvas
}

pub(crate) fn draw_tip(tip: Tip, s: f32, fonts: &Fonts) -> Canvas {
    const SIZE: f32 = 12.0;
    const KEYS: f32 = 11.0;
    const PADDING: f32 = 10.0;
    const GAP: f32 = 10.0;

    let words = fonts.words(SIZE).width(tip.text);
    let keys = fonts.numbers(KEYS).width(tip.keys);
    let gap = if tip.keys.is_empty() { 0.0 } else { GAP };
    let (mut canvas, area) = start(s, 2.0 * PADDING + words + gap + keys, TIP_HEIGHT);
    let radius = 6.0 * s;
    canvas.shadow(
        area,
        radius,
        (4.0 * s, 16.0 * s),
        BLACK,
        0.5 * theme().shade,
    );
    canvas.fill(area, radius, |_, _| (theme().panel, 1.0));
    canvas.border(area, radius, s.max(1.0), theme().border, 1.0);
    let line = TIP_HEIGHT * s;
    let at = |x: f32| (area.left + x * s, area.top);
    canvas.write(
        fonts.words(SIZE * s),
        tip.text,
        at(PADDING),
        line,
        theme().text,
    );
    let place = at(PADDING + words + gap);
    canvas.write(
        fonts.numbers(KEYS * s),
        tip.keys,
        place,
        line,
        theme().muted,
    );
    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: (u32, u32) = (1920, 1080);

    fn bar(small: bool, at: [f32; 2]) -> Bar {
        let tools = vec![
            (Tool::Release, false),
            (Tool::Mute, true),
            (Tool::Hide, false),
        ];
        Bar {
            face: Face {
                small,
                tools,
                over: None,
            },
            at,
            visible: 1.0,
            dragged: false,
            menu: Vec::new(),
            opened: Tool::Size,
        }
    }

    fn with_menu(at: [f32; 2], lines: usize) -> Bar {
        let mut bar = bar(false, at);
        bar.face.tools.insert(1, (Tool::Size, false));
        let item = |i| Item {
            text: format!("Line {i}"),
            aside: "1920 x 1080".into(),
            on: i == 1,
            line: i == 2,
        };
        bar.menu = (0..lines).map(item).collect();
        bar
    }

    #[test]
    fn the_menu_is_inside_of_every_window() {
        for at in [[0.0, 0.0], [1.0, 1.0], [0.5, 0.5]] {
            for window in [WINDOW, (100, 60), (300, 2000), (5120, 1440)] {
                for scale in [0.5, 1.0, 1.75] {
                    let bar = with_menu(at, 10);
                    let ([x, y, width, height], _) = bar.menu_place(window, scale).unwrap();
                    assert!(x >= 0.0 && y >= 0.0);
                    assert!(x + width <= window.0 as f32, "{window:?} {scale}");
                    assert!(y + height <= window.1 as f32, "{window:?} {scale}");
                }
            }
        }
        with_menu([0.5, 0.0], 10).menu_place((0, 0), 1.0);
        // It needs its button.
        let mut bar = with_menu([0.5, 0.0], 3);
        bar.face.tools.remove(1);
        assert_eq!(bar.menu_place(WINDOW, 1.0), None);
        assert_eq!(with_menu([0.5, 0.0], 0).menu_place(WINDOW, 1.0), None);
    }

    #[test]
    fn every_line_of_the_menu_is_where_it_is_drawn() {
        for at in [[0.3, 0.0], [0.3, 1.0]] {
            for scale in [1.0, 1.5] {
                let mut bar = with_menu(at, 9);
                let ([left, top, _, height], unit) = bar.menu_place(WINDOW, scale).unwrap();
                let spot = |y: f32| bar.spot((left + 40.0, y), WINDOW, scale);
                for line in 0..9 {
                    let y = top + (MENU_EDGE + (line as f32 + 0.5) * LINE) * unit;
                    assert_eq!(spot(y), Some(Spot::Item(line)));
                }
                assert_eq!(spot(top + 1.0), Some(Spot::Menu));
                assert_eq!(spot(top + height - 1.0), Some(Spot::Menu));
                bar.face.over = Some(Spot::Tool(Tool::Size));
                assert_eq!(bar.tip(), None);
            }
        }
    }

    #[test]
    fn it_is_inside_of_every_window() {
        for small in [true, false] {
            for at in [[0.0, 0.0], [1.0, 1.0], [0.5, 0.0], [-9.0, f32::MAX]] {
                for window in [WINDOW, (100, 60), (5120, 1440)] {
                    for scale in [0.5, 1.0, 1.75, f32::NAN] {
                        let [x, y, width, height] = bar(small, at).place(window, scale);
                        assert!(x >= 0.0 && y >= 0.0);
                        assert!(x + width <= window.0 as f32, "{window:?} {scale}");
                        assert!(y + height <= window.1 as f32, "{window:?} {scale}");
                    }
                }
            }
        }
        // Minimised windows can have no size at all.
        bar(false, [0.5, 0.0]).place((0, 0), 1.0);
    }

    #[test]
    fn every_button_is_where_it_is_drawn() {
        for scale in [1.0, 1.5, 2.0] {
            let bar = bar(false, [0.3, 0.6]);
            let [left, top, ..] = bar.place(WINDOW, scale);
            let spot = |x: f32| bar.spot((left + x * scale, top + 18.0 * scale), WINDOW, scale);
            assert_eq!(spot(10.0), Some(Spot::Grip));
            assert_eq!(spot(43.0), Some(Spot::Tool(Tool::Release)));
            assert_eq!(spot(58.0), Some(Spot::Grip));
            assert_eq!(spot(73.0), Some(Spot::Tool(Tool::Mute)));
            assert_eq!(spot(103.0), Some(Spot::Tool(Tool::Hide)));
            assert_eq!(spot(-1.0), None);
            assert_eq!(spot(127.0), None);
        }
        let small = bar(true, [0.0, 0.0]);
        assert_eq!(small.spot((20.0, 20.0), WINDOW, 1.0), Some(Spot::Logo));
        assert_eq!(small.spot((f32::NAN, 20.0), WINDOW, 1.0), None);
    }

    #[test]
    fn it_goes_where_it_is_dragged() {
        for small in [true, false] {
            let mut bar = bar(small, [0.5, 0.0]);
            bar.move_to((300.0, 400.0), WINDOW, 1.0);
            let [x, y, ..] = bar.place(WINDOW, 1.0);
            assert!((x - 300.0).abs() <= 1.0 && (y - 400.0).abs() <= 1.0);
            bar.move_to((-500.0, 9999.0), WINDOW, 1.0);
            assert_eq!(bar.at, [0.0, 1.0]);
            // A window without room does not change where it belongs.
            bar.move_to((3.0, 3.0), (2, 2), 1.0);
            assert_eq!(bar.at, [0.0, 1.0]);
        }
    }

    #[test]
    fn words_about_a_button_stay_in_the_window() {
        let size = (300, 106);
        for at in [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]] {
            let mut bar = bar(false, at);
            bar.face.over = Some(Spot::Tool(Tool::Hide));
            assert!(bar.tip().is_some());
            let [x, y, width, height] = bar.tip_place(size, 40.0, WINDOW, 1.0);
            assert!(x + 40.0 >= 0.0 && x + width - 40.0 <= 1920.0);
            assert!(y + 40.0 >= 0.0 && y + height - 40.0 <= 1080.0);
            bar.dragged = true;
            assert_eq!(bar.tip(), None);
        }
    }

    #[test]
    fn everything_can_be_drawn() {
        for scale in [0.1, 1.0, 1.25, 5.0] {
            for small in [true, false] {
                let (width, height) = draw_bar(&bar(small, [0.0; 2]).face, scale).size();
                assert!(width > 0 && height > 0);
            }
            let menu = with_menu([0.0; 2], 9).menu;
            draw_menu(&menu, Some(3), scale, &Fonts::new());
        }
    }
}
