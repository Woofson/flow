//! Decides whether a program holds the mouse, as games do to look around.

use std::time::Duration;

/// Windows also hides the pointer while somebody types, and videos do it after a while. It
/// comes back with the next movement then. In a game, it stays away for longer than this.
const STAYS: Duration = Duration::from_millis(150);

/// What can be seen of the pointer at one moment.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub hidden: bool,
    /// It cannot leave a part of the screen.
    pub confined: bool,
    /// When the client last moved it, if ever.
    pub moved: Option<Duration>,
}

#[derive(Default)]
pub struct Hold {
    hidden: Option<Duration>,
    /// The first movement that was seen while it was hidden.
    moved: Option<Duration>,
}

impl Hold {
    /// Call this often. Returns whether the mouse is held now.
    pub fn look(&mut self, seen: Seen, now: Duration) -> bool {
        if !seen.hidden {
            *self = Self::default();
            return false;
        }
        let since = *self.hidden.get_or_insert(now);
        if self.moved.is_none() {
            self.moved = seen.moved.filter(|moved| *moved >= since);
        }
        seen.confined
            || self
                .moved
                .is_some_and(|moved| now.saturating_sub(moved) >= STAYS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn seen(hidden: bool, confined: bool, moved: u64) -> Seen {
        Seen {
            hidden,
            confined,
            moved: Some(ms(moved)),
        }
    }

    #[test]
    fn a_game_holds_the_mouse() {
        let mut hold = Hold::default();
        assert!(!hold.look(seen(false, true, 0), ms(10)));
        // Hidden and confined can be nothing else.
        assert!(hold.look(seen(true, true, 0), ms(20)));
        assert!(!hold.look(seen(false, true, 0), ms(30)));
        // In full screen, it is not confined to less than the screen.
        assert!(!hold.look(seen(true, false, 0), ms(40)));
        assert!(!hold.look(seen(true, false, 50), ms(50)));
        assert!(!hold.look(seen(true, false, 190), ms(190)));
        assert!(hold.look(seen(true, false, 200), ms(200)));
        assert!(hold.look(seen(true, false, 200), ms(5000)));
        assert!(!hold.look(seen(false, false, 200), ms(5010)));
    }

    #[test]
    fn typing_does_not_hold_the_mouse() {
        let mut hold = Hold::default();
        // Moved before, but not since it was hidden.
        for now in (0..10_000).step_by(8) {
            assert!(!hold.look(seen(true, false, 0), ms(now + 1)));
        }
        // It comes back with the first movement.
        assert!(!hold.look(seen(true, false, 10_001), ms(10_002)));
        assert!(!hold.look(seen(false, false, 10_003), ms(10_010)));
        assert!(!hold.look(seen(true, false, 10_003), ms(10_300)));
    }
}
