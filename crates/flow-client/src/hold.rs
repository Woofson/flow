//! Holds a picture back until just before the screen's refresh, where a newer one could
//! not replace it any more.

use std::time::Duration;

use flow_decode::Lead;

/// Only pictures that come clearly faster than the screen can replace each other.
const FASTER: f64 = 1.1;
/// How many pictures say how long the work takes, and how many of them may take longer:
/// a hiccup says nothing about the next picture.
const MEMORY: usize = 32;
const HICCUPS: usize = 3;
/// More pictures than this never queue up between us and the screen.
const LONGEST_QUEUE: u32 = 4;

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
pub struct Hold {
    lead: Lead,
    /// For each of the last pictures, the oldest one is replaced next.
    work: [Duration; MEMORY],
    oldest: usize,
    /// The last refresh that got a picture. A second one would only wait for the next.
    served: Duration,
    /// The time between two refreshes.
    every: Duration,
    /// `until` has said when to hand over the picture that is drawn next.
    planned: bool,
    /// Others were handed over, so there may be a queue.
    unplanned: bool,
}

impl Hold {
    pub fn new(lead: Lead) -> Self {
        Self {
            lead,
            work: [Duration::ZERO; MEMORY],
            oldest: 0,
            served: Duration::ZERO,
            every: Duration::ZERO,
            planned: false,
            // The black picture at the start.
            unplanned: true,
        }
    }

    /// Everything has to be handed over by `until`, or it would queue.
    pub fn queues(&self) -> bool {
        self.lead.queues
    }

    /// Something else has changed how pictures get to the screen, so there may be a queue.
    pub fn may_have_queued(&mut self) {
        self.unplanned = true;
    }

    /// Decoding and drawing one picture took so much `work`, without waiting, and ended at
    /// `end`.
    pub fn drawn(&mut self, work: Duration, end: Duration) {
        self.work[self.oldest] = work;
        self.oldest = (self.oldest + 1) % MEMORY;
        if !std::mem::take(&mut self.planned) {
            self.unplanned = true;
            return;
        }
        if self.lead.queues && end > self.served && !self.every.is_zero() {
            // Too late, so it takes the next refresh. That may be the one after a long break.
            let missed = (end - self.served).as_nanos() / self.every.as_nanos() + 1;
            self.served += self.every * u32::try_from(missed).unwrap_or(1);
        }
    }

    /// Until when a picture should wait for a newer one, if that can help. `rate` is how
    /// many come per second. Call it once for each picture that will be shown.
    pub fn until(&mut self, now: Duration, rate: u16, refresh: Refresh) -> Option<Duration> {
        let Refresh { next, every } = refresh;
        let Lead {
            least,
            spare,
            queues,
        } = self.lead;
        let useful = f64::from(rate) * every.as_secs_f64() >= FASTER && every / 2 >= least;
        if !(queues || useful) {
            return None;
        }
        let mut work = self.work;
        work.sort_unstable();
        // Never without any wait: then we would wait for the screen now and then, and that
        // would look like work.
        let most = if queues { every * 3 / 4 } else { every / 2 };
        let margin = (work[MEMORY - 1 - HICCUPS] + spare).max(least).min(most);
        let mut refresh = next;
        // The time of the same refresh is not the same to the microsecond every time.
        while refresh.saturating_sub(margin) < now || refresh < self.served + every / 2 {
            refresh += every.max(Duration::from_millis(1));
        }
        if std::mem::take(&mut self.unplanned) && queues {
            // Leaves the screen the time to show all of them.
            refresh += every * LONGEST_QUEUE;
        }
        (self.served, self.every, self.planned) = (refresh, every, true);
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

    const NEWEST: Lead = Lead {
        least: us(3000),
        spare: us(1000),
        queues: false,
    };
    const QUEUE: Lead = Lead {
        least: us(5000),
        spare: us(4000),
        queues: true,
    };

    #[test]
    fn a_picture_waits_until_just_before_the_refresh() {
        let mut hold = Hold::new(NEWEST);
        assert_eq!(hold.until(us(90_000), 120, SCREEN), Some(us(97_000)));
        // This one comes too late.
        assert_eq!(hold.until(us(98_000), 120, SCREEN), Some(us(113_667)));
    }

    #[test]
    fn every_refresh_gets_one_picture() {
        let mut hold = Hold::new(NEWEST);
        (0..MEMORY).for_each(|_| hold.drawn(us(3000), us(0)));
        assert_eq!(hold.until(us(90_000), 120, SCREEN), Some(us(96_000)));
        // Now there seems to be time for another one.
        (0..MEMORY).for_each(|_| hold.drawn(us(1000), us(0)));
        let next = us(100_010);
        let again = Refresh { next, ..SCREEN };
        assert_eq!(hold.until(us(96_500), 120, again), Some(us(113_677)));
    }

    #[test]
    fn nothing_waits_if_the_screen_is_fast_enough() {
        let mut hold = Hold::new(NEWEST);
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
            let mut hold = Hold::new(NEWEST);
            work.iter().for_each(|work| hold.drawn(us(*work), us(0)));
            SCREEN.next - hold.until(us(90_000), 120, SCREEN).unwrap()
        };
        assert_eq!(margin(&[5000; MEMORY]), us(6000));
        // Some hiccups change nothing.
        let mut work = [1000; MEMORY];
        work[5..5 + HICCUPS].fill(60_000);
        assert_eq!(margin(&work), NEWEST.least);
        // It always waits a little, however slow it is.
        assert_eq!(margin(&[60_000; MEMORY]), SCREEN.every / 2);
        // What was long ago is forgotten.
        assert_eq!(
            margin(&[[60_000; MEMORY], [1000; MEMORY]].concat()),
            NEWEST.least
        );
    }

    #[test]
    fn what_has_queued_is_shown_first() {
        let mut hold = Hold::new(QUEUE);
        let gap = SCREEN.every * LONGEST_QUEUE;
        let soon = Some(us(95_000));
        let later = soon.map(|soon| soon + gap);
        // The black picture at the start.
        assert_eq!(hold.until(us(90_000), 120, SCREEN), later);
        hold.drawn(us(1000), us(96_000) + gap);
        hold.served = Duration::ZERO;
        assert_eq!(hold.until(us(90_000), 120, SCREEN), soon);
        hold.drawn(us(1000), us(96_000));
        hold.may_have_queued();
        hold.served = Duration::ZERO;
        assert_eq!(hold.until(us(90_000), 120, SCREEN), later);
        hold.drawn(us(1000), us(96_000));
        // The screen was gone for a while, so nobody asked when to draw.
        hold.drawn(us(1000), us(96_000));
        hold.served = Duration::ZERO;
        assert_eq!(hold.until(us(90_000), 120, SCREEN), later);
    }

    #[test]
    fn nothing_queues() {
        let mut hold = Hold::new(QUEUE);
        hold.unplanned = false;
        // Also if they do not come faster than the screen shows them.
        assert_eq!(hold.until(us(90_000), 30, SCREEN), Some(us(95_000)));
        hold.drawn(us(1000), us(96_000));
        let refresh = |n: u64| Refresh {
            next: SCREEN.next + SCREEN.every * n as u32,
            ..SCREEN
        };
        let until = hold.until(us(97_000), 30, refresh(0));
        assert_eq!(until, Some(refresh(1).next - us(5000)));
        // This one misses its refresh, so it takes the one that the next one would get.
        hold.drawn(us(1000), refresh(1).next + us(100));
        let until = hold.until(refresh(1).next + us(200), 30, refresh(2));
        assert_eq!(until, Some(refresh(3).next - us(5000)));
        // After a long break, nothing waits any more.
        let later = refresh(50).next - us(10_000);
        let until = hold.until(later, 30, refresh(50));
        assert_eq!(until, Some(refresh(50).next - us(5000)));
    }

    #[test]
    fn strange_times_do_no_harm() {
        let mut hold = Hold::new(NEWEST);
        for (next, every) in [(0, 0), (0, 16_667), (1, 1), (u64::MAX / 2, 16_667)] {
            let refresh = Refresh {
                next: us(next),
                every: us(every),
            };
            hold.until(us(5), 120, refresh);
            let mut hold = Hold::new(QUEUE);
            hold.until(us(5), 120, refresh);
            hold.drawn(us(5), us(1 << 40));
            hold.until(us(5), 120, refresh);
        }
    }
}
