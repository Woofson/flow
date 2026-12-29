//! Finds out whether a program holds the mouse, as games do to look around.
//!
//! Hyprland does not tell that, and says that the pointer is hidden even if it is not. But
//! while a program holds the mouse, the pointer does not go to the places that we ask for.
//! It does not stand still either: with Xwayland, it follows the movement that the game
//! gets. So only places count, and never movement.

use crate::hyprland::Point;

/// Places are rounded several times on the way.
const NEAR: i32 = 2;
/// Somebody else can move the pointer once at the wrong moment, but hardly twice.
const SURE: u8 = 2;
/// How far away the place is that we ask for to see whether the pointer goes there.
const NUDGE: i32 = 8;

#[derive(Default)]
pub struct Grip {
    held: bool,
    /// Looks in a row that say the opposite of `held`.
    against: u8,
    last: Option<Point>,
}

impl Grip {
    pub fn is_held(&self) -> bool {
        self.held
    }

    /// The pointer was `seen` here after we asked for this place. Returns whether the
    /// mouse is held if that has changed.
    pub fn look(&mut self, asked: Point, seen: Point) -> Option<bool> {
        let last = self.last.replace(seen);
        let held = if near(asked, seen) {
            false
        } else if last.is_some_and(|last| near(last, seen)) {
            true
        } else {
            // Something else has moved it.
            return None;
        };
        self.count(held)
    }

    /// The same for a place from [`nudge`], while the mouse is held.
    pub fn look_after_nudge(&mut self, asked: Point, seen: Point) -> Option<bool> {
        self.last = Some(seen);
        self.count(!near(asked, seen))
    }

    fn count(&mut self, held: bool) -> Option<bool> {
        if held == self.held {
            self.against = 0;
            return None;
        }
        self.against += 1;
        if self.against < SURE {
            return None;
        }
        self.against = 0;
        self.held = held;
        Some(held)
    }
}

/// A place close to `from`, towards `middle` so that it is on the same screen.
pub fn nudge(from: Point, middle: Point) -> Point {
    let step = |from: i32, middle: i32| if from < middle { NUDGE } else { -NUDGE };
    Point {
        x: from.x + step(from.x, middle.x),
        y: from.y + step(from.y, middle.y),
    }
}

pub fn near(a: Point, b: Point) -> bool {
    (a.x - b.x).abs() <= NEAR && (a.y - b.y).abs() <= NEAR
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    const MIDDLE: Point = Point { x: 500, y: 500 };

    fn held() -> Grip {
        let mut grip = Grip::default();
        let looks = [20, 40, 60].map(|x| grip.look(at(x, 5), MIDDLE));
        assert_eq!(looks, [None, None, Some(true)]);
        grip
    }

    #[test]
    fn a_game_takes_the_mouse_and_gives_it_back() {
        let mut grip = held();
        // The pointer follows what the game gets, but not what we ask for.
        for x in (0..900).step_by(30) {
            let asked = nudge(at(x, 500), MIDDLE);
            assert_eq!(grip.look_after_nudge(asked, at(x, 500)), None);
            assert!(grip.is_held());
        }
        let asked = nudge(MIDDLE, MIDDLE);
        assert_eq!(grip.look_after_nudge(asked, asked), None);
        assert_eq!(grip.look_after_nudge(asked, asked), Some(false));
        assert!(!grip.is_held());
    }

    #[test]
    fn one_odd_look_changes_nothing() {
        let mut grip = Grip::default();
        let looks = [
            (at(10, 5), at(10, 5)),
            (at(300, 5), at(10, 5)),
            (at(310, 5), at(310, 5)),
            (at(600, 5), at(310, 5)),
            (at(610, 5), at(610, 5)),
        ];
        assert_eq!(looks.map(|(a, s)| grip.look(a, s)), [None; 5]);

        let mut grip = held();
        let asked = nudge(MIDDLE, MIDDLE);
        for seen in [asked, MIDDLE, asked, MIDDLE] {
            assert_eq!(grip.look_after_nudge(asked, seen), None);
        }
    }

    #[test]
    fn a_resting_mouse_says_nothing() {
        let mut grip = Grip::default();
        assert_eq!([(); 10].map(|()| grip.look(at(5, 5), at(5, 5))), [None; 10]);
    }

    #[test]
    fn nudges_are_seen_and_stay_on_the_screen() {
        for from in [at(0, 0), at(999, 999), at(0, 999), MIDDLE] {
            let to = nudge(from, MIDDLE);
            assert!(!near(from, to));
            assert!((0..1000).contains(&to.x) && (0..1000).contains(&to.y));
        }
    }
}
