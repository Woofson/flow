//! The rhythm of a screen, learned from the times of its refreshes.

use std::time::Duration;

/// No screen is refreshed faster or slower than this.
const SHORTEST: Duration = Duration::from_millis(1);
const LONGEST: Duration = Duration::from_millis(100);
/// So many times that do not fit in a row mean that the screen has changed.
const CHANGED: u32 = 8;
/// Without a refresh for this long, the screen is off.
const OFF: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default)]
pub struct Rhythm {
    last: Duration,
    every: Duration,
    odd: u32,
}

impl Rhythm {
    /// The screen was refreshed at `at`.
    pub fn refreshed(&mut self, at: Duration) {
        let gap = at.saturating_sub(self.last);
        self.last = at;
        if !(SHORTEST..=LONGEST).contains(&gap) {
            return;
        }
        if self.every.is_zero() || self.odd >= CHANGED {
            (self.every, self.odd) = (gap, 0);
        } else if gap.abs_diff(self.every) < self.every / 10 {
            // We are told a little late, and not always equally late.
            self.every = (self.every * 31 + gap) / 32;
            self.odd = 0;
        } else {
            self.odd += 1;
        }
    }

    /// The first refresh after `now`, and the time between two.
    pub fn next(&self, now: Duration) -> Option<(Duration, Duration)> {
        let since = now.saturating_sub(self.last);
        if self.every.is_zero() || since > OFF {
            return None;
        }
        let passed = (since.as_nanos() / self.every.as_nanos()) as u32;
        Some((self.last + self.every * (passed + 1), self.every))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    #[test]
    fn the_next_refresh_follows_from_the_last_ones() {
        let mut rhythm = Rhythm::default();
        assert_eq!(rhythm.next(us(5)), None);
        rhythm.refreshed(us(1_000_000));
        assert_eq!(rhythm.next(us(1_000_005)), None);
        rhythm.refreshed(us(1_010_000));
        assert_eq!(
            rhythm.next(us(1_010_000)),
            Some((us(1_020_000), us(10_000)))
        );
        // Two were missed.
        assert_eq!(
            rhythm.next(us(1_034_000)),
            Some((us(1_040_000), us(10_000)))
        );
        // The screen went off.
        assert_eq!(rhythm.next(us(2_100_000)), None);
    }

    #[test]
    fn small_errors_and_gaps_change_little() {
        let mut rhythm = Rhythm::default();
        for n in 100..400 {
            if n % 7 != 0 {
                rhythm.refreshed(us(n * 10_000 + n % 3 * 100));
            }
        }
        let (_, every) = rhythm.next(us(3_990_000)).unwrap();
        assert!(every.abs_diff(us(10_000)) < us(100), "{every:?}");
    }

    #[test]
    fn another_rate_is_learned() {
        let mut rhythm = Rhythm::default();
        (100..200).for_each(|n| rhythm.refreshed(us(n * 16_000)));
        (400..420).for_each(|n| rhythm.refreshed(us(n * 8_000)));
        assert_eq!(rhythm.next(us(3_352_001)).unwrap().1, us(8_000));
    }
}
