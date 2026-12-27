//! Repeats the key that is held, as keyboards do by themselves. Windows does not do it for
//! keys that a program presses.

use std::time::Duration;

pub struct Typematic {
    /// From the press to the first repeat.
    delay: Duration,
    /// From one repeat to the next.
    every: Duration,
    /// The key, and when it is due.
    held: Option<(u16, Duration)>,
}

impl Typematic {
    /// Takes the settings of Windows: the delay from 0 to 3 for about 250 ms to 1 s, and
    /// the speed from 0 to 31 for about 2.5 to 30 times per second.
    pub fn new(delay: u32, speed: u32) -> Self {
        let per_second = 2.5 + 27.5 * f64::from(speed.min(31)) / 31.0;
        Self {
            delay: Duration::from_millis(250) * (delay.min(3) + 1),
            every: Duration::from_secs_f64(1.0 / per_second),
            held: None,
        }
    }

    /// Only the key that was pressed last repeats, and none does after its release.
    pub fn key(&mut self, code: u16, down: bool, now: Duration) {
        if down {
            self.held = Some((code, now + self.delay));
        } else if self.held.is_some_and(|(held, _)| held == code) {
            self.held = None;
        }
    }

    /// The key to press again now, if any. Repeats that were missed are left out.
    pub fn due(&mut self, now: Duration) -> Option<u16> {
        let (code, at) = self.held.as_mut().filter(|(_, at)| *at <= now)?;
        *at += self.every;
        if *at <= now {
            *at = now + self.every;
        }
        Some(*code)
    }

    /// How long until the next one.
    pub fn next(&self, now: Duration) -> Option<Duration> {
        self.held.map(|(_, at)| at.saturating_sub(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// When keys repeat, if somebody looks every millisecond.
    fn repeats(keys: &mut Typematic, from: u64, to: u64) -> Vec<(u64, u16)> {
        let look = |at| Some((at, keys.due(ms(at))?));
        (from..to).filter_map(look).collect()
    }

    #[test]
    fn a_held_key_repeats_after_the_delay() {
        let mut keys = Typematic::new(1, 31);
        keys.key(30, true, ms(0));
        assert_eq!(keys.next(ms(100)), Some(ms(400)));
        let seen = repeats(&mut keys, 0, 1500);
        assert_eq!(seen[0], (500, 30));
        assert!((29..=31).contains(&seen.len()), "{}", seen.len());
        keys.key(30, false, ms(1500));
        assert_eq!(keys.next(ms(1500)), None);
        assert!(repeats(&mut keys, 1500, 5000).is_empty());
    }

    #[test]
    fn only_the_last_key_repeats() {
        let mut keys = Typematic::new(0, 0);
        keys.key(42, true, ms(0));
        keys.key(30, true, ms(100));
        // Another key's release changes nothing.
        keys.key(42, false, ms(200));
        let seen = repeats(&mut keys, 0, 1200);
        assert_eq!(seen, [(350, 30), (750, 30), (1150, 30)]);
        // The key from before does not start again.
        keys.key(42, true, ms(1200));
        keys.key(31, true, ms(1210));
        keys.key(31, false, ms(1220));
        assert!(repeats(&mut keys, 1220, 5000).is_empty());
    }

    #[test]
    fn missed_repeats_do_not_come_all_at_once() {
        let mut keys = Typematic::new(0, 31);
        keys.key(30, true, ms(0));
        assert_eq!(keys.due(ms(3000)), Some(30));
        assert_eq!(keys.due(ms(3001)), None);
        assert_eq!(keys.due(ms(3034)), Some(30));
    }

    #[test]
    fn strange_settings_do_no_harm() {
        let mut keys = Typematic::new(u32::MAX, u32::MAX);
        keys.key(30, true, ms(0));
        assert_eq!(keys.next(ms(0)), Some(ms(1000)));
    }
}
