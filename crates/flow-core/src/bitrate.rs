//! Chooses the bitrate of the video, so that it follows the network before packets queue
//! up.

use std::time::Duration;

/// How often the bitrate can change.
const STEP: Duration = Duration::from_millis(100);
/// After slowing down, wait this long before trying more again.
const HOLD: Duration = Duration::from_secs(1);
const START: u32 = 10_000_000;
const MIN: u32 = 1_000_000;

/// What the network can take.
#[derive(Clone, Copy, Debug)]
pub struct Path {
    /// Bytes that may be on their way at once.
    pub window: u64,
    /// The time to the other side and back.
    pub travel: Duration,
}

#[derive(Debug)]
pub struct Bitrate {
    /// What this host allows.
    allowed: u32,
    /// What counts: that, or less if the client wants less.
    max: u32,
    current: u32,
    /// Video bytes since the last step.
    sent: u64,
    last_step: Duration,
    hold_until: Duration,
    /// The bitrate at which it last had to slow down. Well below that, it can rise fast,
    /// for example after a short interruption.
    trouble: f64,
}

impl Bitrate {
    /// Starts low and never goes above `max` bits per second, nor above what the client
    /// wants, as in [`Self::limit`].
    pub fn new(max: u32, wanted: u32, now: Duration) -> Self {
        let mut new = Self {
            allowed: max,
            max,
            current: 0,
            sent: 0,
            last_step: now,
            hold_until: Duration::ZERO,
            trouble: f64::INFINITY,
        };
        new.limit(wanted);
        new.current = START.min(new.max);
        new
    }

    /// The client wants no more than this, or whatever is allowed, if it is 0. Counts from the
    /// next step on.
    pub fn limit(&mut self, bits: u32) {
        self.max = match bits {
            0 => self.allowed,
            bits => bits.max(MIN).min(self.allowed),
        };
    }

    /// In bits per second.
    pub fn current(&self) -> u32 {
        self.current
    }

    pub fn sent(&mut self, bytes: usize) {
        self.sent += bytes as u64;
    }

    /// Returns the new bitrate if the encoder has to change it. `stuck` means that
    /// packets have been waiting to leave this computer for too long.
    pub fn step(&mut self, now: Duration, path: Path, stuck: bool) -> Option<u32> {
        let elapsed = now.saturating_sub(self.last_step);
        if elapsed < STEP {
            return None;
        }
        let used = self.sent as f64 * 8.0 / elapsed.as_secs_f64();
        self.sent = 0;
        self.last_step = now;

        let current = f64::from(self.current);
        // The rest is for extra packets, headers and larger frames.
        let share = 0.7 * 8.0 / path.travel.as_secs_f64().max(1e-6);
        let possible = path.window as f64 * share;
        let mut wanted = current;
        if stuck {
            wanted *= 0.7;
        } else if used >= current / 2.0 && now >= self.hold_until {
            // A bitrate that is not used says nothing about the network.
            let far_below = current < self.trouble * 0.8;
            wanted *= if far_below { 1.25 } else { 1.04 };
        }
        wanted = wanted.min(possible);
        if wanted < current {
            if now >= self.hold_until {
                self.trouble = current;
            }
            self.hold_until = now + HOLD;
        }
        let wanted = wanted.clamp(f64::from(MIN.min(self.max)), f64::from(self.max)) as u32;
        // Tiny changes are not worth a call to the driver.
        if wanted.abs_diff(self.current) < self.current / 50 && wanted != self.max {
            return None;
        }
        let changed = wanted != self.current;
        self.current = wanted;
        changed.then_some(wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: u32 = 50_000_000;

    #[test]
    fn the_client_can_lower_the_limit_but_not_raise_it() {
        let mut now = Duration::ZERO;
        let mut bitrate = Bitrate::new(MAX, 0, now);
        run(&mut bitrate, &mut now, 2, 1.0, path(1000));
        for (wanted, counts) in [
            (20_000_000, 20_000_000),
            (5_000_000, 5_000_000),
            (1, MIN),
            (u32::MAX, MAX),
            (30_000_000, 30_000_000),
            (0, MAX),
        ] {
            bitrate.limit(wanted);
            run(&mut bitrate, &mut now, 10, 1.0, path(1000));
            assert_eq!(bitrate.current(), counts, "{wanted}");
        }
        assert_eq!(Bitrate::new(MAX, 5_000_000, now).current(), 5_000_000);
        // A host that allows very little still wins.
        let mut small = Bitrate::new(500_000, 0, now);
        small.limit(1);
        run(&mut small, &mut now, 1, 1.0, path(1000));
        assert_eq!(small.current(), 500_000);
    }

    fn path(megabits: u64) -> Path {
        Path {
            window: megabits * 1_000_000 / 8 / 100,
            travel: Duration::from_millis(10),
        }
    }

    /// Runs for some seconds with a stream that uses this share of its bitrate.
    fn run(bitrate: &mut Bitrate, now: &mut Duration, seconds: u32, share: f64, path: Path) {
        for _ in 0..seconds * 10 {
            *now += STEP;
            bitrate.sent((f64::from(bitrate.current()) / 80.0 * share) as usize);
            bitrate.step(*now, path, false);
        }
    }

    #[test]
    fn it_rises_to_the_limit_when_there_is_room() {
        let mut now = Duration::ZERO;
        let mut bitrate = Bitrate::new(MAX, 0, now);
        run(&mut bitrate, &mut now, 1, 1.0, path(1000));
        assert_eq!(bitrate.current(), MAX);
    }

    #[test]
    fn it_does_not_rise_when_little_is_sent() {
        let mut now = Duration::ZERO;
        let mut bitrate = Bitrate::new(MAX, 0, now);
        run(&mut bitrate, &mut now, 10, 0.2, path(1000));
        assert_eq!(bitrate.current(), START);
    }

    #[test]
    fn it_stays_below_what_the_network_can_take() {
        let mut now = Duration::ZERO;
        let mut bitrate = Bitrate::new(MAX, 0, now);
        run(&mut bitrate, &mut now, 2, 1.0, path(1000));
        run(&mut bitrate, &mut now, 1, 1.0, path(20));
        assert_eq!(bitrate.current(), 14_000_000);
        run(&mut bitrate, &mut now, 3, 1.0, path(1000));
        assert_eq!(bitrate.current(), MAX);
    }

    #[test]
    fn it_comes_back_quickly_but_is_careful_near_the_last_trouble() {
        let mut now = Duration::ZERO;
        let mut bitrate = Bitrate::new(MAX, 0, now);
        run(&mut bitrate, &mut now, 2, 1.0, path(1000));
        for _ in 0..5 {
            now += STEP;
            bitrate.step(now, path(1000), true);
        }
        assert!(bitrate.current() < 10_000_000);
        run(&mut bitrate, &mut now, 2, 1.0, path(1000));
        let near = bitrate.current();
        assert!((40_000_000..MAX).contains(&near), "{near}");
        run(&mut bitrate, &mut now, 1, 1.0, path(1000));
        assert!(bitrate.current() < near * 3 / 2);
    }

    #[test]
    fn waiting_packets_slow_it_down_to_the_minimum() {
        let mut now = Duration::ZERO;
        let mut bitrate = Bitrate::new(MAX, 0, now);
        for _ in 0..20 {
            now += STEP;
            bitrate.step(now, path(1000), true);
        }
        assert_eq!(bitrate.current(), MIN);
        let mut small = Bitrate::new(500_000, 0, now);
        assert_eq!(small.step(now + STEP, path(0), true), None);
        assert_eq!(small.current(), 500_000);
    }
}
