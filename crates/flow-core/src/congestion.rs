//! Decides how much may be on its way through the network at once.
//!
//! The usual controllers take every lost packet as a sign of a full network and slow
//! down a lot. That suits downloads, but live video cannot wait, and it repairs small
//! losses itself. This one slows down when packets start to queue up somewhere, which
//! shows as a longer travel time, or when many of them are lost.

use std::{
    any::Any,
    sync::Arc,
    time::{Duration, Instant},
};

use quinn::congestion::{Controller, ControllerFactory};
use quinn_proto::RttEstimator;

const START: u64 = 128 * 1024;
const MIN: u64 = 16 * 1024;
const MAX: u64 = 16 * 1024 * 1024;
/// A travel time this much above the shortest one means that packets are queuing.
const QUEUE: Duration = Duration::from_millis(10);
/// More loss than this, in percent, is not just a bad cable or radio.
const LOSS: u64 = 10;
/// The shortest travel time is measured again after this long, because the route can
/// change.
const FORGET: Duration = Duration::from_secs(10);
/// If slowing down this many times in a row does not shorten the travel time, it is the
/// route that got longer and not a queue.
const PATIENCE: u32 = 8;
/// A round has at least this many bytes, so that its travel time means something.
const ENOUGH: u64 = 20 * 1200;
/// Loss is judged over this many bytes. With fewer, a few packets that are lost by chance
/// would look like a full network.
const ENOUGH_FOR_LOSS: u64 = 100 * 1200;

#[derive(Debug, Default)]
pub(crate) struct Config;

impl ControllerFactory for Config {
    fn build(self: Arc<Self>, now: Instant, _: u16) -> Box<dyn Controller> {
        Box::new(Steady::new(now))
    }
}

/// What happened during about one round trip.
#[derive(Clone, Copy, Debug)]
struct Round {
    start: Instant,
    acked: u64,
    shortest: Duration,
    most_in_flight: u64,
}

impl Round {
    fn new(start: Instant) -> Self {
        Self {
            start,
            acked: 0,
            shortest: Duration::MAX,
            most_in_flight: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct Steady {
    window: u64,
    round: Round,
    /// Bytes that arrived and that were lost since loss was last judged.
    arrived: u64,
    lost: u64,
    /// The shortest travel times in this period and the one before.
    shortest: [Duration; 2],
    period: Instant,
    /// How often in a row a queue was the reason to slow down.
    queued: u32,
}

impl Steady {
    fn new(now: Instant) -> Self {
        Self {
            window: START,
            round: Round::new(now),
            arrived: 0,
            lost: 0,
            shortest: [Duration::MAX; 2],
            period: now,
            queued: 0,
        }
    }

    fn acked(&mut self, now: Instant, travel: Duration, bytes: u64) {
        self.round.acked += bytes;
        self.arrived += bytes;
        self.round.shortest = self.round.shortest.min(travel);
        if now.saturating_duration_since(self.period) > FORGET {
            self.shortest = [Duration::MAX, self.shortest[0]];
            self.period = now;
        }
        self.shortest[0] = self.shortest[0].min(travel);
    }

    fn end_round(&mut self, now: Instant, in_flight: u64) {
        self.round.most_in_flight = self.round.most_in_flight.max(in_flight + self.round.acked);
        let shortest = self.shortest[0].min(self.shortest[1]);
        let long_enough = now.saturating_duration_since(self.round.start) >= shortest;
        let total = self.arrived + self.lost;
        let suspicious = self.lost * 100 > total * LOSS;
        let lossy = suspicious && total >= ENOUGH_FOR_LOSS;
        if !lossy && (!long_enough || self.round.acked < ENOUGH) {
            return;
        }
        let queue = self.round.shortest.saturating_sub(shortest);
        let used = self.round.most_in_flight.min(self.window);
        let queuing = queue > QUEUE.max(shortest / 4);
        self.queued = if queuing { self.queued + 1 } else { 0 };
        if self.queued > PATIENCE {
            self.shortest = [self.round.shortest, Duration::MAX];
            self.period = now;
            self.queued = 0;
        } else if queuing || lossy {
            self.window = (used * 4 / 5).max(MIN);
        } else if used >= self.window / 2 && !suspicious {
            self.window = (self.window * 3 / 2).min(MAX);
        }
        self.round = Round::new(now);
        if total >= ENOUGH_FOR_LOSS {
            (self.arrived, self.lost) = (0, 0);
        }
    }
}

impl Controller for Steady {
    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, _: bool, _: &RttEstimator) {
        self.acked(now, now.saturating_duration_since(sent), bytes);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, _: bool, _: Option<u64>) {
        self.end_round(now, in_flight);
    }

    fn on_congestion_event(&mut self, _: Instant, _: Instant, persistent: bool, lost: u64) {
        self.lost += lost;
        if persistent {
            self.window = MIN;
        }
    }

    fn on_mtu_update(&mut self, _: u16) {}

    fn window(&self) -> u64 {
        self.window
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        START
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs rounds of 10 ms in which `bytes` arrive after `travel` and `lost` do not.
    fn run(
        steady: &mut Steady,
        now: &mut Instant,
        rounds: u32,
        travel: u64,
        bytes: u64,
        lost: u64,
    ) {
        for _ in 0..rounds {
            *now += Duration::from_millis(10);
            steady.acked(*now, Duration::from_millis(travel), bytes);
            steady.lost += lost;
            steady.end_round(*now, 0);
        }
    }

    #[test]
    fn some_loss_does_not_slow_it_down() {
        let mut now = Instant::now();
        let mut steady = Steady::new(now);
        run(&mut steady, &mut now, 100, 10, 50_000, 2000);
        assert_eq!(steady.window, START);
    }

    #[test]
    fn it_grows_only_when_the_window_is_used() {
        let mut now = Instant::now();
        let mut steady = Steady::new(now);
        run(&mut steady, &mut now, 1, 10, START, 0);
        assert_eq!(steady.window, START * 3 / 2);
        run(&mut steady, &mut now, 100, 10, 30_000, 0);
        assert_eq!(steady.window, START * 3 / 2);
        run(&mut steady, &mut now, 100, 10, MAX, 0);
        assert_eq!(steady.window, MAX);
    }

    #[test]
    fn a_queue_or_heavy_loss_slows_it_down() {
        let mut now = Instant::now();
        let mut steady = Steady::new(now);
        run(&mut steady, &mut now, 1, 10, 50_000, 0);
        run(&mut steady, &mut now, 1, 25, 50_000, 0);
        assert_eq!(steady.window, 40_000);
        // This much loss is still normal.
        run(&mut steady, &mut now, 1, 10, 24_000, 8000);
        assert_eq!(steady.window, 60_000);
        run(&mut steady, &mut now, 20, 10, 30_000, 20_000);
        assert!(steady.window < 30_000, "{}", steady.window);
    }

    #[test]
    fn a_longer_route_is_accepted_soon() {
        let mut now = Instant::now();
        let mut steady = Steady::new(now);
        run(&mut steady, &mut now, 1, 10, 50_000, 0);
        run(&mut steady, &mut now, PATIENCE, 40, 50_000, 0);
        assert!(steady.window < 20_000);
        // Rounds take 40 ms now.
        run(&mut steady, &mut now, 60, 40, 30_000, 0);
        assert!(steady.window > 50_000, "{}", steady.window);
    }
}
