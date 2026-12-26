//! Holds a picture back until just before the screen's refresh, where a newer one could
//! not replace it any more.

use std::time::Duration;

/// Showing a picture has to begin at least this long before the refresh. Measured with an
/// RTX 3050: with 2 ms, some refreshes were missed.
const LEAST: Duration = Duration::from_millis(3);
/// What Windows needs besides our own work.
const SPARE: Duration = Duration::from_millis(1);
/// Only pictures that come clearly faster than the screen can replace each other.
const FASTER: f64 = 1.1;
/// How many pictures say how long the work takes, and how many of them may take longer:
/// a hiccup says nothing about the next picture.
const MEMORY: usize = 32;
const HICCUPS: usize = 3;

/// When the screen is refreshed.
#[derive(Clone, Copy, Debug)]
pub struct Refresh {
    pub next: Duration,
    /// The time between two.
    pub every: Duration,
}

/// Tells about the first refresh after a time, if it can.
pub type Clock = Box<dyn Fn(Duration) -> Option<Refresh>>;

/// Remembers how long decoding and drawing take here.
#[derive(Default)]
pub struct Hold {
    /// For each of the last pictures, the oldest one is replaced next.
    work: [Duration; MEMORY],
    oldest: usize,
    /// The last refresh that got a picture. A second one would only wait for the next.
    served: Duration,
}

impl Hold {
    /// Decoding and drawing one picture took this long, without waiting.
    pub fn worked(&mut self, work: Duration) {
        self.work[self.oldest] = work;
        self.oldest = (self.oldest + 1) % MEMORY;
    }

    /// Until when a picture should wait for a newer one, if that can help. `rate` is how
    /// many come per second. Call it once for each picture that will be shown.
    pub fn until(&mut self, now: Duration, rate: u16, refresh: Refresh) -> Option<Duration> {
        let Refresh { next, every } = refresh;
        if f64::from(rate) * every.as_secs_f64() < FASTER || every / 2 < LEAST {
            return None;
        }
        let mut work = self.work;
        work.sort_unstable();
        // Never without any wait: then we would wait for the screen now and then, and that
        // would look like work.
        let margin = (work[MEMORY - 1 - HICCUPS] + SPARE).clamp(LEAST, every / 2);
        let mut refresh = next;
        // Windows does not tell the same refresh to the microsecond every time.
        if refresh.saturating_sub(margin) < now || refresh < self.served + every / 2 {
            refresh += every;
        }
        self.served = refresh;
        Some(refresh.saturating_sub(margin))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    const SCREEN: Refresh = Refresh {
        next: us(100_000),
        every: us(16_667),
    };

    #[test]
    fn a_picture_waits_until_just_before_the_refresh() {
        let mut hold = Hold::default();
        assert_eq!(hold.until(us(90_000), 120, SCREEN), Some(us(97_000)));
        // This one comes too late.
        assert_eq!(hold.until(us(98_000), 120, SCREEN), Some(us(113_667)));
    }

    #[test]
    fn every_refresh_gets_one_picture() {
        let mut hold = Hold::default();
        (0..MEMORY).for_each(|_| hold.worked(us(3000)));
        assert_eq!(hold.until(us(90_000), 120, SCREEN), Some(us(96_000)));
        // Now there seems to be time for another one.
        (0..MEMORY).for_each(|_| hold.worked(us(1000)));
        let next = us(100_010);
        let again = Refresh { next, ..SCREEN };
        assert_eq!(hold.until(us(96_500), 120, again), Some(us(113_677)));
    }

    #[test]
    fn nothing_waits_if_the_screen_is_fast_enough() {
        let mut hold = Hold::default();
        for rate in [0, 24, 30, 60] {
            assert_eq!(hold.until(us(90_000), rate, SCREEN), None);
        }
        assert!(hold.until(us(90_000), 75, SCREEN).is_some());
        let every = us(8333);
        assert_eq!(
            hold.until(us(90_000), 120, Refresh { every, ..SCREEN }),
            None
        );
        // No time is left to wait on such a screen.
        let every = us(4167);
        assert_eq!(
            hold.until(us(90_000), 480, Refresh { every, ..SCREEN }),
            None
        );
    }

    #[test]
    fn a_slower_computer_begins_earlier() {
        // Begins `margin` before the refresh, after pictures that took this long.
        let margin = |work: &[u64]| {
            let mut hold = Hold::default();
            work.iter().for_each(|work| hold.worked(us(*work)));
            SCREEN.next - hold.until(us(90_000), 120, SCREEN).unwrap()
        };
        assert_eq!(margin(&[5000; MEMORY]), us(6000));
        // Some hiccups change nothing.
        let mut work = [1000; MEMORY];
        work[5..5 + HICCUPS].fill(60_000);
        assert_eq!(margin(&work), LEAST);
        // It always waits a little, however slow it is.
        assert_eq!(margin(&[60_000; MEMORY]), SCREEN.every / 2);
        // What was long ago is forgotten.
        assert_eq!(margin(&[[60_000; MEMORY], [1000; MEMORY]].concat()), LEAST);
    }

    #[test]
    fn strange_times_do_no_harm() {
        let mut hold = Hold::default();
        for (next, every) in [(0, 0), (0, 16_667), (1, 1), (u64::MAX / 2, 16_667)] {
            let refresh = Refresh {
                next: us(next),
                every: us(every),
            };
            hold.until(us(5), 120, refresh);
        }
    }
}
