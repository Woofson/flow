//! What the toolbar does when the mouse is on it. It works like the one of Remote.

use std::{fs, path::PathBuf, time::Duration};

use flow_decode::{Bar, Face, Item, Spot, Tool};
use winit::{event::MouseButton, window::CursorIcon};

use crate::say;

/// As in Remote: what counts as a double click and as moving, and how to get a hidden
/// toolbar back.
const DOUBLE: Duration = Duration::from_millis(350);
/// Nobody means the second half of a double click for what appears under the mouse.
const SAME_CLICK: Duration = Duration::from_millis(500);
const STILL: f32 = 6.0;
const TOP_EDGE: f32 = 3.0;
const HOLD_AT_EDGE: Duration = Duration::from_secs(1);
/// How visible it is while the mouse is elsewhere.
const FAINT: f32 = 0.35;
const FAINT_SMALL: f32 = 0.55;

/// In the middle of the top.
const USUAL: [f32; 2] = [0.5, 0.0];

/// The size of the window, and how large the desktop wants things to be.
pub type Room = ((u32, u32), f32);

/// Who a press of a mouse button is for.
#[derive(Debug, PartialEq, Eq)]
pub enum Press {
    /// The toolbar has nothing to do with it.
    Other,
    /// The toolbar has done what there was to do.
    Done,
    Use(Tool),
    /// The user has chosen this line of the menu of this button, counted from the top.
    Pick(Tool, usize),
}

/// What the toolbar has to know about the rest.
#[derive(Default)]
pub struct Status {
    /// Which buttons there are, and which are on.
    pub tools: Vec<(Tool, bool)>,
    /// This computer has the mouse, and not the host.
    pub free: bool,
    /// The mouse is held for a game, so it cannot get to the toolbar.
    pub locked: bool,
    /// The buttons that open a menu, and what it says.
    pub menus: Vec<(Tool, Vec<Item>)>,
}

/// What the left button holds.
enum Grab {
    Tool(Tool),
    /// A line of the menu, or something else in it.
    Menu(Spot),
    Move {
        from: (f32, f32),
        /// From the corner of the toolbar to the mouse.
        inside: (f32, f32),
        spot: Spot,
    },
}

pub struct Toolbar {
    bar: Bar,
    hidden: bool,
    /// Visible for now although it is hidden.
    called: bool,
    /// The menu of this button is open.
    open: Option<Tool>,
    status: Status,
    /// Where the mouse is, if it is in the window.
    mouse: Option<(f32, f32)>,
    grab: Option<Grab>,
    /// These went down elsewhere, so the toolbar is not in their way until they are up.
    others: Vec<MouseButton>,
    clicked: Option<Duration>,
    /// When and where a click has changed something.
    used: Option<(Duration, (f32, f32))>,
    /// Since when the mouse is at the top edge.
    at_edge: Option<Duration>,
    /// Remembers where it was the last time.
    file: Option<PathBuf>,
}

impl Toolbar {
    pub fn new(file: Option<PathBuf>) -> Self {
        let saved = file.as_ref().and_then(|file| fs::read_to_string(file).ok());
        let (at, small, hidden) = saved
            .and_then(|text| read(&text))
            .unwrap_or((USUAL, false, false));
        Self {
            bar: Bar {
                face: Face {
                    small,
                    ..Face::default()
                },
                at,
                visible: 1.0,
                dragged: false,
                menu: Vec::new(),
                opened: Tool::Size,
            },
            hidden,
            called: false,
            open: None,
            status: Status::default(),
            mouse: None,
            grab: None,
            others: Vec::new(),
            clicked: None,
            used: None,
            at_edge: None,
            file,
        }
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    fn is_there(&self) -> bool {
        !self.status.locked && (!self.hidden || self.called)
    }

    /// What to draw now.
    pub fn bar(&self) -> Option<Bar> {
        self.is_there().then(|| Bar {
            visible: if self.has_mouse() || self.open.is_some() || self.status.free {
                1.0
            } else if self.bar.face.small {
                FAINT_SMALL
            } else {
                FAINT
            },
            ..self.bar.clone()
        })
    }

    pub fn update(&mut self, status: Status, room: Room) {
        if !status.free {
            self.called = false;
        }
        self.status = status;
        self.bar.face.tools.clone_from(&self.status.tools);
        if !self.is_there() {
            self.let_go();
        }
        self.look(room);
    }

    /// What the menu of this button says, if it has one.
    fn menu(&self, tool: Tool) -> Option<&Vec<Item>> {
        let mut menus = self.status.menus.iter();
        let (_, menu) = menus.find(|(its, _)| *its == tool)?;
        Some(menu).filter(|menu| !menu.is_empty())
    }

    /// Finds out what the mouse is on.
    fn look(&mut self, (window, scale): Room) {
        let has_room = self.is_there() && !self.bar.face.small;
        self.open = self
            .open
            .filter(|tool| has_room && self.menu(*tool).is_some());
        self.bar.menu.clear();
        if let Some(tool) = self.open {
            self.bar.menu = self.menu(tool).cloned().unwrap_or_default();
            self.bar.opened = tool;
        }
        let free = self.is_there() && self.others.is_empty();
        let mouse = self.mouse.filter(|_| free);
        self.bar.face.over = mouse.and_then(|at| self.bar.spot(at, window, scale));
    }

    fn let_go(&mut self) {
        if self.grab.take().is_some() && self.bar.dragged {
            self.save();
        }
        self.bar.dragged = false;
    }

    /// The host does not hear about the mouse meanwhile.
    pub fn has_mouse(&self) -> bool {
        self.grab.is_some() || self.bar.face.over.is_some()
    }

    pub fn cursor(&self) -> Option<CursorIcon> {
        if self.bar.dragged {
            return Some(CursorIcon::Grabbing);
        }
        self.bar.face.over.map(|spot| match spot {
            Spot::Grip => CursorIcon::Grab,
            Spot::Tool(_) | Spot::Logo | Spot::Item(_) => CursorIcon::Pointer,
            Spot::Menu => CursorIcon::Default,
        })
    }

    pub fn moved(&mut self, (x, y): (f64, f64), room: Room, now: Duration) {
        let mouse = (x as f32, y as f32);
        self.mouse = Some(mouse);
        if let Some(Grab::Move { from, inside, .. }) = &self.grab {
            let far = (mouse.0 - from.0).hypot(mouse.1 - from.1);
            if self.bar.dragged || far >= STILL * room.1 {
                self.bar.dragged = true;
                let corner = (mouse.0 - inside.0, mouse.1 - inside.1);
                self.bar.move_to(corner, room.0, room.1);
            }
        }
        let waits = self.hidden && !self.is_there() && !self.status.locked;
        self.at_edge = if waits && self.others.is_empty() && mouse.1 < TOP_EDGE {
            self.at_edge.or(Some(now))
        } else {
            None
        };
        self.look(room);
    }

    /// The mouse is not in the window any more.
    pub fn left(&mut self, room: Room) {
        self.mouse = None;
        self.at_edge = None;
        self.look(room);
    }

    /// The window does not hear any more when buttons go up.
    pub fn lost_focus(&mut self, room: Room) {
        self.others.clear();
        self.at_edge = None;
        self.open = None;
        self.let_go();
        self.look(room);
    }

    pub fn button(&mut self, button: MouseButton, down: bool, room: Room, now: Duration) -> Press {
        let press = if down {
            self.down(button, room, now)
        } else {
            self.up(button, now)
        };
        self.look(room);
        press
    }

    fn down(&mut self, button: MouseButton, (window, scale): Room, now: Duration) -> Press {
        let same = |(at, place): (Duration, (f32, f32)), mouse: (f32, f32)| {
            let far = (mouse.0 - place.0).hypot(mouse.1 - place.1);
            now.saturating_sub(at) < SAME_CLICK && far < STILL * scale
        };
        if button == MouseButton::Left
            && let (Some(used), Some(mouse)) = (self.used, self.mouse)
            && same(used, mouse)
        {
            return Press::Done;
        }
        let was_open = self.open.is_some();
        let stays = match self.bar.face.over {
            Some(Spot::Item(_) | Spot::Menu) => true,
            // Letting go closes it, or opens the other one.
            Some(Spot::Tool(tool)) => self.menu(tool).is_some(),
            _ => false,
        };
        self.open = self.open.filter(|_| stays);
        let (Some(spot), Some(mouse)) = (self.bar.face.over, self.mouse) else {
            // This click only closes the menu.
            if was_open || self.grab.is_some() {
                return Press::Done;
            }
            if !self.others.contains(&button) {
                self.others.push(button);
            }
            self.at_edge = None;
            return Press::Other;
        };
        if button == MouseButton::Left {
            let [left, top, ..] = self.bar.place(window, scale);
            self.grab = Some(match spot {
                Spot::Tool(tool) => Grab::Tool(tool),
                Spot::Item(_) | Spot::Menu => Grab::Menu(spot),
                Spot::Grip | Spot::Logo => Grab::Move {
                    from: mouse,
                    inside: (mouse.0 - left, mouse.1 - top),
                    spot,
                },
            });
        }
        if button == MouseButton::Middle && matches!(spot, Spot::Grip | Spot::Logo) {
            self.bar.at = USUAL;
            self.save();
        }
        Press::Done
    }

    fn up(&mut self, button: MouseButton, now: Duration) -> Press {
        if let Some(i) = self.others.iter().position(|other| *other == button) {
            self.others.swap_remove(i);
            return Press::Other;
        }
        if button != MouseButton::Left {
            return Press::Done;
        }
        let before = self.clicked.take();
        let dragged = self.bar.dragged;
        let Some(grab) = self.grab.take() else {
            return Press::Done;
        };
        self.bar.dragged = false;
        match grab {
            Grab::Move { .. } if dragged => self.save(),
            Grab::Move {
                spot: Spot::Logo, ..
            } => self.shrink(false, now),
            Grab::Move { .. } => {
                if before.is_some_and(|before| now.saturating_sub(before) < DOUBLE) {
                    self.shrink(true, now);
                } else {
                    self.clicked = Some(now);
                }
            }
            // Whoever moves away before letting go does not want it.
            Grab::Tool(tool) if self.bar.face.over == Some(Spot::Tool(tool)) => match tool {
                Tool::Shrink => self.shrink(true, now),
                tool if self.menu(tool).is_some() => {
                    self.open = (self.open != Some(tool)).then_some(tool);
                    self.has_used(now);
                }
                // Clicked several times on purpose.
                Tool::Stats => return Press::Use(tool),
                tool => {
                    self.has_used(now);
                    return Press::Use(tool);
                }
            },
            Grab::Tool(_) => {}
            Grab::Menu(Spot::Item(line)) if self.bar.face.over == Some(Spot::Item(line)) => {
                self.has_used(now);
                if let Some(tool) = self.open.take() {
                    return Press::Pick(tool, line);
                }
            }
            Grab::Menu(_) => {}
        }
        Press::Done
    }

    fn has_used(&mut self, now: Duration) {
        self.used = self.mouse.map(|mouse| (now, mouse));
    }

    fn shrink(&mut self, small: bool, now: Duration) {
        self.has_used(now);
        self.bar.face.small = small;
        self.save();
    }

    /// Shows it although it is hidden, until the host has the mouse again.
    pub fn call(&mut self) {
        self.called = true;
    }

    pub fn hide(&mut self, hidden: bool) {
        self.hidden = hidden;
        self.called = false;
        self.at_edge = None;
        self.save();
    }

    /// When to look whether the mouse is still at the edge.
    pub fn due(&self) -> Option<Duration> {
        self.at_edge.map(|since| since + HOLD_AT_EDGE)
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let text = write(self.bar.at, self.bar.face.small, self.hidden);
        if let Err(e) = fs::write(file, text) {
            say(&format!("the place of the toolbar cannot be saved: {e}"));
        }
    }
}

fn write([x, y]: [f32; 2], small: bool, hidden: bool) -> String {
    let shape = if small { "button" } else { "bar" };
    let hidden = if hidden { "hidden" } else { "shown" };
    format!("{x:.4} {y:.4} {shape} {hidden}\n")
}

/// Nothing if somebody else wrote the file.
fn read(text: &str) -> Option<([f32; 2], bool, bool)> {
    let mut words = text.split_whitespace();
    let mut part = || {
        let number: f32 = words.next()?.parse().ok()?;
        (0.0..=1.0).contains(&number).then_some(number)
    };
    let at = [part()?, part()?];
    let mut either = |yes, no| match words.next()? {
        word if word == yes => Some(true),
        word if word == no => Some(false),
        _ => None,
    };
    Some((at, either("button", "bar")?, either("hidden", "shown")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: Room = ((1920, 1080), 1.0);
    const LEFT: MouseButton = MouseButton::Left;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn item(text: &str) -> Item {
        Item {
            text: text.into(),
            aside: String::new(),
            on: false,
            line: false,
        }
    }

    fn status(free: bool, locked: bool) -> Status {
        Status {
            tools: vec![
                (Tool::Release, free),
                (Tool::Keys, false),
                (Tool::Size, false),
                (Tool::Shrink, false),
            ],
            free,
            locked,
            menus: vec![
                (Tool::Keys, ["lock", "delete"].map(item).to_vec()),
                (Tool::Size, ["one", "two", "three"].map(item).to_vec()),
            ],
        }
    }

    fn toolbar() -> Toolbar {
        let mut toolbar = Toolbar::new(None);
        toolbar.update(status(false, false), ROOM);
        toolbar
    }

    /// The middle of what is drawn at `spot`.
    fn find(toolbar: &Toolbar, spot: Spot) -> (f64, f64) {
        let bar = toolbar.bar().unwrap();
        let [left, top, width, height] = bar.place(ROOM.0, ROOM.1);
        let y = top + height / 2.0;
        let mut all = (0..width as u16).map(|x| (left + f32::from(x) + 3.0, y));
        let (x, y) = all
            .find(|at| bar.spot(*at, ROOM.0, ROOM.1) == Some(spot))
            .unwrap();
        (f64::from(x) + 3.0, f64::from(y))
    }

    fn click(toolbar: &mut Toolbar, now: u64) -> Press {
        assert_eq!(toolbar.button(LEFT, true, ROOM, ms(now)), Press::Done);
        toolbar.button(LEFT, false, ROOM, ms(now + 20))
    }

    #[test]
    fn clicks_on_it_are_not_for_the_host() {
        let mut toolbar = toolbar();
        toolbar.moved((500.0, 500.0), ROOM, ms(0));
        assert!(!toolbar.has_mouse());
        assert_eq!(toolbar.button(LEFT, true, ROOM, ms(1)), Press::Other);
        // Something is dragged on the host, and the toolbar is not in its way.
        let release = find(&toolbar, Spot::Tool(Tool::Release));
        toolbar.moved(release, ROOM, ms(2));
        assert!(!toolbar.has_mouse());
        assert_eq!(toolbar.button(LEFT, false, ROOM, ms(3)), Press::Other);

        assert!(toolbar.has_mouse());
        assert_eq!(click(&mut toolbar, 10), Press::Use(Tool::Release));
        let right = MouseButton::Right;
        // The second half of a double click does nothing.
        assert_eq!(click(&mut toolbar, 150), Press::Done);
        assert_eq!(toolbar.button(right, true, ROOM, ms(1040)), Press::Done);
        assert_eq!(toolbar.button(right, false, ROOM, ms(1041)), Press::Done);

        // Pressed here and let go elsewhere does nothing, on either side.
        assert_eq!(toolbar.button(LEFT, true, ROOM, ms(1050)), Press::Done);
        toolbar.moved((500.0, 500.0), ROOM, ms(1051));
        assert!(toolbar.has_mouse());
        assert_eq!(toolbar.button(LEFT, false, ROOM, ms(1052)), Press::Done);
        assert!(!toolbar.has_mouse());
    }

    #[test]
    fn it_can_be_dragged_shrunk_and_opened() {
        let mut toolbar = toolbar();
        let (x, y) = find(&toolbar, Spot::Grip);
        toolbar.moved((x, y), ROOM, ms(0));
        toolbar.button(LEFT, true, ROOM, ms(1));
        toolbar.moved((x + 2.0, y), ROOM, ms(2));
        assert!(!toolbar.bar().unwrap().dragged);
        toolbar.moved((x + 200.0, y + 300.0), ROOM, ms(3));
        assert!(toolbar.bar().unwrap().dragged);
        toolbar.button(LEFT, false, ROOM, ms(4));
        let (new_x, new_y) = find(&toolbar, Spot::Grip);
        assert!((new_x - x - 200.0).abs() < 2.0 && (new_y - y - 300.0).abs() < 2.0);

        // Slow clicks do nothing, two fast ones shrink it.
        toolbar.moved((new_x, new_y), ROOM, ms(5));
        click(&mut toolbar, 1000);
        click(&mut toolbar, 2000);
        assert!(!toolbar.bar().unwrap().face.small);
        click(&mut toolbar, 2200);
        assert!(toolbar.bar().unwrap().face.small);
        let logo = find(&toolbar, Spot::Logo);
        toolbar.moved(logo, ROOM, ms(3000));
        // A double click opens it too, and does not reach what is there then.
        assert_eq!(click(&mut toolbar, 3001), Press::Done);
        assert_eq!(click(&mut toolbar, 3200), Press::Done);
        assert!(!toolbar.bar().unwrap().face.small);
        let shrink = find(&toolbar, Spot::Tool(Tool::Shrink));
        toolbar.moved(shrink, ROOM, ms(4000));
        assert_eq!(click(&mut toolbar, 4001), Press::Done);
        assert!(toolbar.bar().unwrap().face.small);

        let middle = MouseButton::Middle;
        let logo = find(&toolbar, Spot::Logo);
        toolbar.moved(logo, ROOM, ms(5000));
        assert_eq!(toolbar.button(middle, true, ROOM, ms(5001)), Press::Done);
        assert_eq!(toolbar.button(middle, false, ROOM, ms(5002)), Press::Done);
        assert_eq!(toolbar.bar().unwrap().at, USUAL);
    }

    /// With "only the toolbar", this is the only way back to the host.
    #[test]
    fn a_hidden_toolbar_comes_when_the_mouse_is_given_back() {
        for small in [false, true] {
            let mut toolbar = toolbar();
            toolbar.bar.face.small = small;
            toolbar.hide(true);
            assert!(toolbar.bar().is_none());
            // As the window does it, from a game that holds the mouse.
            toolbar.update(status(false, true), ROOM);
            toolbar.call();
            toolbar.update(status(true, false), ROOM);
            for _ in 0..3 {
                toolbar.lost_focus(ROOM);
                toolbar.update(status(true, false), ROOM);
                assert!(toolbar.bar().is_some_and(|bar| bar.visible == 1.0));
            }
            // Hidden again meanwhile, it comes back when the window explains the way.
            toolbar.hide(true);
            assert!(toolbar.bar().is_none());
            toolbar.call();
            toolbar.update(status(true, false), ROOM);
            assert!(toolbar.bar().is_some());
            toolbar.update(status(false, false), ROOM);
            assert!(toolbar.bar().is_none());
        }
    }

    #[test]
    fn a_menu_opens_and_closes() {
        let mut toolbar = toolbar();
        let button = find(&toolbar, Spot::Tool(Tool::Size));
        let is_open = |toolbar: &Toolbar| !toolbar.bar().unwrap().menu.is_empty();
        let line = |toolbar: &Toolbar, wanted: usize| {
            let bar = toolbar.bar().unwrap();
            let below = (0..400).map(|y| (button.0 as f32, button.1 as f32 + y as f32));
            let mut all = below.filter(|at| bar.spot(*at, ROOM.0, ROOM.1).is_some());
            let found = all.find(|at| bar.spot(*at, ROOM.0, ROOM.1) == Some(Spot::Item(wanted)));
            let (x, y) = found.unwrap();
            (f64::from(x), f64::from(y) + 5.0)
        };
        let open = |toolbar: &mut Toolbar, now: u64| {
            toolbar.moved(button, ROOM, ms(now));
            assert_eq!(click(toolbar, now + 1), Press::Done);
            assert!(is_open(toolbar));
        };
        open(&mut toolbar, 0);
        toolbar.moved(line(&toolbar, 1), ROOM, ms(100));
        assert!(toolbar.has_mouse());
        assert_eq!(click(&mut toolbar, 101), Press::Pick(Tool::Size, 1));
        assert!(!is_open(&toolbar));

        // Its button closes it too.
        open(&mut toolbar, 1000);
        assert_eq!(click(&mut toolbar, 2000), Press::Done);
        assert!(!is_open(&toolbar));

        // A click elsewhere closes it, and is not for the host. The next one is.
        open(&mut toolbar, 3000);
        toolbar.moved((500.0, 900.0), ROOM, ms(3100));
        assert_eq!(click(&mut toolbar, 3101), Press::Done);
        assert!(!is_open(&toolbar));
        assert_eq!(toolbar.button(LEFT, true, ROOM, ms(3200)), Press::Other);
        assert_eq!(toolbar.button(LEFT, false, ROOM, ms(3201)), Press::Other);

        // Let go on another line does nothing.
        open(&mut toolbar, 4000);
        toolbar.moved(line(&toolbar, 0), ROOM, ms(4100));
        toolbar.button(LEFT, true, ROOM, ms(4101));
        toolbar.moved(line(&toolbar, 2), ROOM, ms(4102));
        assert_eq!(toolbar.button(LEFT, false, ROOM, ms(4103)), Press::Done);
        assert!(is_open(&toolbar));

        // The host cannot change its size any more, or a game takes the mouse.
        let mut without = status(false, false);
        without.menus.pop();
        toolbar.update(without, ROOM);
        assert!(!is_open(&toolbar));
        toolbar.update(status(false, false), ROOM);
        assert!(!is_open(&toolbar));
        open(&mut toolbar, 5000);
        toolbar.update(status(false, true), ROOM);
        toolbar.update(status(false, false), ROOM);
        assert!(!is_open(&toolbar));
    }

    #[test]
    fn one_menu_takes_the_place_of_the_other() {
        let mut toolbar = toolbar();
        let texts = |toolbar: &Toolbar| {
            let bar = toolbar.bar().unwrap();
            let first = bar.menu.first().map(|item| item.text.clone());
            (first.unwrap_or_default(), bar.opened)
        };
        for (i, (tool, first)) in [
            (Tool::Size, "one"),
            (Tool::Keys, "lock"),
            (Tool::Size, "one"),
        ]
        .into_iter()
        .enumerate()
        {
            let now = 1000 * i as u64;
            toolbar.moved(find(&toolbar, Spot::Tool(tool)), ROOM, ms(now));
            assert_eq!(click(&mut toolbar, now + 1), Press::Done);
            assert_eq!(texts(&toolbar), (first.to_owned(), tool));
        }
        // The one of a button that is gone closes, and the other one does not open.
        let mut without = status(false, false);
        without.menus.pop();
        toolbar.update(without, ROOM);
        assert_eq!(texts(&toolbar).0, "");
    }

    #[test]
    fn a_hidden_one_comes_back() {
        let mut toolbar = toolbar();
        toolbar.hide(true);
        assert_eq!(toolbar.bar(), None);
        // At the top edge for long enough.
        toolbar.moved((900.0, 1.0), ROOM, ms(100));
        toolbar.moved((905.0, 0.0), ROOM, ms(600));
        assert_eq!(toolbar.due(), Some(ms(1100)));
        toolbar.moved((905.0, 9.0), ROOM, ms(700));
        assert_eq!(toolbar.due(), None);
        // While this computer has the mouse.
        toolbar.call();
        toolbar.update(status(true, false), ROOM);
        assert_eq!(toolbar.bar().unwrap().visible, 1.0);
        toolbar.update(status(false, false), ROOM);
        assert_eq!(toolbar.bar(), None);
        toolbar.hide(false);
        assert!(toolbar.bar().unwrap().visible < 1.0);
    }

    #[test]
    fn it_is_gone_while_a_game_holds_the_mouse() {
        let mut toolbar = toolbar();
        let grip = find(&toolbar, Spot::Grip);
        toolbar.moved(grip, ROOM, ms(0));
        toolbar.button(LEFT, true, ROOM, ms(1));
        toolbar.moved((grip.0 + 50.0, 300.0), ROOM, ms(2));
        toolbar.update(status(false, true), ROOM);
        assert_eq!(toolbar.bar(), None);
        assert!(!toolbar.has_mouse());
        assert_eq!(toolbar.button(LEFT, true, ROOM, ms(3)), Press::Other);
        toolbar.lost_focus(ROOM);
        toolbar.update(status(true, false), ROOM);
        assert!(toolbar.has_mouse());
    }

    #[test]
    fn its_place_is_remembered() {
        for (at, small, hidden) in [([0.5, 0.0], false, true), ([1.0, 0.25], true, false)] {
            assert_eq!(read(&write(at, small, hidden)), Some((at, small, hidden)));
        }
        for text in [
            "",
            "0.5",
            "NaN 0 bar shown",
            "7 0 bar shown",
            "0 0 x shown",
            "\0",
        ] {
            assert_eq!(read(text), None);
        }
    }
}
