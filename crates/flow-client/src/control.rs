//! Who has the mouse and keyboard: this computer or the host.

use std::{sync::Arc, time::Duration};

use flow_core::input::Hands;
use flow_decode::fit;
use flow_proto::{
    control::Pointer,
    input::{Button, WHEEL_STEP},
};
use winit::{
    event::{ElementState, MouseButton, MouseScrollDelta},
    event_loop::ActiveEventLoop,
    keyboard::PhysicalKey,
    window::{CursorGrabMode, CursorIcon, CustomCursor, Window},
};

use crate::{
    keys, say,
    settings::{Clicks, HandOver, Meaning},
    system::Shortcuts,
};

/// Touchpads count in pixels. This many are one step of a wheel, as in most programs.
const PIXELS: f64 = 50.0;

pub struct Control {
    window: Arc<Window>,
    shortcuts: Shortcuts,
    /// Missing until the host takes input, and after the connection has ended.
    hands: Option<Arc<Hands>>,
    /// The size of the host's picture.
    picture: (u32, u32),
    /// What the host's pointer looks like, if that is known.
    look: Option<CustomCursor>,
    game: GameMouse,
    focused: bool,
    /// The user has not taken the mouse and keyboard back.
    wanted: bool,
    /// How the host gets them again.
    way: HandOver,
    clicks: Clicks,
    /// Where the mouse is in the window.
    mouse: (f64, f64),
    /// The mouse is held in the window, for a game.
    locked: bool,
    /// What the mouse looks like on the toolbar, while it is there.
    on_toolbar: Option<CursorIcon>,
    /// Parts of a wheel step that were not sent yet.
    wheel: (f64, f64),
}

impl Control {
    pub fn new(window: &Arc<Window>) -> Self {
        Self {
            shortcuts: Shortcuts::new(window),
            window: window.clone(),
            hands: None,
            picture: (0, 0),
            look: None,
            game: GameMouse::default(),
            focused: window.has_focus(),
            wanted: true,
            way: HandOver::default(),
            clicks: Clicks::default(),
            mouse: (0.0, 0.0),
            locked: false,
            on_toolbar: None,
            wheel: (0.0, 0.0),
        }
    }

    /// The host takes input from now on.
    pub fn begin(&mut self, hands: Arc<Hands>, picture: (u32, u32)) {
        self.hands = Some(hands);
        self.picture = picture;
        self.apply();
    }

    /// The host's picture has this size from now on.
    pub fn picture(&mut self, size: (u32, u32)) {
        self.picture = size;
    }

    /// The connection has ended.
    pub fn end(&mut self) {
        self.shortcuts.go_to(None);
        self.hands = None;
        self.apply();
    }

    /// The hands, while the host has the mouse and keyboard.
    fn active(&self) -> Option<&Arc<Hands>> {
        self.hands.as_ref().filter(|_| self.focused && self.wanted)
    }

    pub fn is_active(&self) -> bool {
        self.active().is_some()
    }

    /// The user has taken the mouse and keyboard back, or the host never had them.
    pub fn is_free(&self) -> bool {
        self.hands.is_none() || !self.wanted
    }

    /// Whether the host could have the mouse and keyboard.
    pub fn has_host(&self) -> bool {
        self.hands.is_some()
    }

    /// The mouse is held in the window, for a game.
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn is_game_mouse(&self) -> bool {
        self.game.is_on()
    }

    /// How the host gets the mouse and keyboard again, from now on.
    pub fn hand_over(&mut self, way: HandOver) {
        self.way = way;
    }

    /// What the user has to do for that.
    pub fn explain(&self) -> &'static str {
        self.way.explain()
    }

    /// The host has the mouse and keyboard again.
    pub fn take(&mut self) {
        self.wanted = true;
        self.apply();
    }

    /// The mouse is on the toolbar and looks like this, or it is not there any more.
    pub fn on_toolbar(&mut self, cursor: Option<CursorIcon>) {
        if self.on_toolbar != cursor {
            self.on_toolbar = cursor;
            self.apply();
        }
    }

    pub fn pointer(&mut self, events: &ActiveEventLoop, pointer: Option<Pointer>) {
        self.look = pointer.and_then(|p| {
            let (x, y) = p.hot;
            let source = CustomCursor::from_rgba(p.pixels, p.width, p.height, x, y).ok()?;
            Some(events.create_custom_cursor(source))
        });
        self.apply();
    }

    /// A program on the host has taken the mouse for itself, or let go of it.
    pub fn held(&mut self, held: bool) {
        self.game.host_says(held);
        self.apply();
    }

    /// The user wants the other kind of mouse. Returns whether it is the one for games now,
    /// or nothing if the host does not have the mouse.
    pub fn switch_game_mouse(&mut self) -> Option<bool> {
        self.active()?;
        self.game.switch();
        self.apply();
        Some(self.game.is_on())
    }

    pub fn focus(&mut self, focused: bool) {
        self.release();
        self.focused = focused;
        self.apply();
    }

    /// Gives the mouse and keyboard back to this computer. False if it has them already.
    pub fn give_back(&mut self) -> bool {
        let had = self.is_active();
        self.release();
        self.clicks.forget();
        self.wanted = false;
        self.apply();
        had
    }

    /// Nothing is held on the host any more.
    pub fn release(&self) {
        if let Some(hands) = &self.hands {
            hands.release_all();
        }
    }

    /// Presses these keys together on the host, for what the computer in front of the user
    /// keeps for itself. Returns whether the host takes keys.
    pub fn press(&self, together: &[u16]) -> bool {
        let Some(hands) = &self.hands else {
            return false;
        };
        together.iter().for_each(|key| hands.key(*key, true));
        let back = together.iter().rev();
        back.for_each(|key| hands.key(*key, false));
        true
    }

    /// Makes the window behave as the rest says.
    fn apply(&mut self) {
        let active = self.active().cloned();
        self.shortcuts.go_to(active.as_ref());
        let lock = active.is_some() && self.game.is_on();
        if lock != self.locked {
            let mode = if lock {
                CursorGrabMode::Locked
            } else {
                CursorGrabMode::None
            };
            match self.window.set_cursor_grab(mode) {
                Ok(()) => self.locked = lock,
                Err(e) => say(&format!("the mouse cannot be held in the window: {e}")),
            }
        }
        self.window.set_cursor_visible(!lock);
        if let Some(cursor) = self.on_toolbar {
            return self.window.set_cursor(cursor);
        }
        match (&self.look, active) {
            (Some(cursor), Some(_)) => self.window.set_cursor(cursor.clone()),
            _ => self.window.set_cursor(CursorIcon::Default),
        }
    }

    pub fn key(&self, key: PhysicalKey, state: ElementState) {
        if let (Some(hands), Some(number)) = (self.active(), keys::number(key)) {
            hands.key(number, state.is_pressed());
        }
    }

    /// The pointer is here in the window.
    pub fn place(&mut self, x: f64, y: f64) {
        self.mouse = (x, y);
        if let Some(hands) = self.active().filter(|_| !self.locked)
            && let Some((x, y)) = place(self.picture, self.window.inner_size().into(), (x, y))
        {
            hands.place(x, y);
        }
    }

    /// The mouse itself has moved.
    pub fn moved(&self, (x, y): (f64, f64)) {
        if let Some(hands) = self.active().filter(|_| self.locked) {
            hands.moved(x, y);
        }
    }

    /// Returns whether to explain how the host gets the mouse again.
    pub fn button(&mut self, button: MouseButton, state: ElementState, now: Duration) -> bool {
        if self.hands.is_some() && !self.wanted && state.is_pressed() {
            // This click only says that the host shall have the mouse again, if at all.
            let scale = self.window.scale_factor();
            let clicks = &mut self.clicks;
            let meaning = clicks.click(self.way, button, self.mouse, scale, now);
            if meaning == Meaning::HandOver {
                self.take();
            }
            return meaning == Meaning::Explain;
        }
        let button = match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
            MouseButton::Back => Button::Back,
            MouseButton::Forward => Button::Forward,
            MouseButton::Other(_) => return false,
        };
        if let Some(hands) = self.active() {
            hands.button(button, state.is_pressed());
        }
        false
    }

    pub fn wheel(&mut self, delta: MouseScrollDelta) {
        let Some(hands) = self.active().cloned() else {
            return;
        };
        // The window library counts up and left as positive.
        let (x, y) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (-f64::from(x), -f64::from(y)),
            MouseScrollDelta::PixelDelta(by) => (-by.x / PIXELS, -by.y / PIXELS),
        };
        let x = whole(&mut self.wheel.0, x);
        let y = whole(&mut self.wheel.1, y);
        if (x, y) != (0, 0) {
            hands.wheel(x, y);
        }
    }
}

/// Whether movement goes to the host instead of places.
#[derive(Default)]
struct GameMouse {
    held: bool,
    /// What the user wants instead.
    wanted: Option<bool>,
}

impl GameMouse {
    fn is_on(&self) -> bool {
        self.wanted.unwrap_or(self.held)
    }

    fn switch(&mut self) {
        let on = !self.is_on();
        self.wanted = (on != self.held).then_some(on);
    }

    fn host_says(&mut self, held: bool) {
        self.held = held;
        // Switched off by the user, and now the game has let go as well: the next one
        // shall work by itself again. Switched on, it stays on until the user is done.
        if self.wanted == Some(false) && !held {
            self.wanted = None;
        }
    }
}

/// Adds to `rest`, takes the whole parts of a step out, and returns them.
fn whole(rest: &mut f64, steps: f64) -> i16 {
    *rest += steps * f64::from(WHEEL_STEP);
    let whole = rest.trunc().clamp(-32000.0, 32000.0);
    *rest -= whole;
    whole as i16
}

/// Where a point of the window is on the picture, from 0 to 1. Points next to the picture
/// count as its edge.
fn place(picture: (u32, u32), window: (u32, u32), (x, y): (f64, f64)) -> Option<(f64, f64)> {
    let [left, top, width, height] = fit(picture, window).map(f64::from);
    // The last pixel is the edge, not the one after it.
    let part = |v: f64, start: f64, len: f64| {
        (len > 1.0).then(|| ((v - start) / (len - 1.0)).clamp(0.0, 1.0))
    };
    Some((part(x, left, width)?, part(y, top, height)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_on_the_picture_and_not_on_the_bars() {
        // Bars of 1280 pixels on both sides.
        let place = |x, y| place((1920, 1080), (5120, 1440), (x, y));
        assert_eq!(place(1280.0, 0.0), Some((0.0, 0.0)));
        assert_eq!(place(3839.0, 1439.0), Some((1.0, 1.0)));
        assert_eq!(place(0.0, 5000.0), Some((0.0, 1.0)));
        assert_eq!(super::place((1920, 1080), (0, 0), (0.0, 0.0)), None);
    }

    #[test]
    fn the_user_can_overrule_the_host() {
        let mut game = GameMouse::default();
        game.host_says(true);
        assert!(game.is_on());
        game.switch();
        assert!(!game.is_on());
        game.host_says(false);
        game.host_says(true);
        assert!(game.is_on());

        let mut game = GameMouse::default();
        game.switch();
        for held in [true, false] {
            game.host_says(held);
            assert!(game.is_on());
        }
        game.switch();
        assert!(!game.is_on());
    }

    #[test]
    fn small_wheel_steps_add_up() {
        let mut rest = 0.0;
        let sum: i32 = (0..1000).map(|_| i32::from(whole(&mut rest, 0.003))).sum();
        assert!((359..=360).contains(&sum), "{sum}");
    }
}
