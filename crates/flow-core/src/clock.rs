//! Compares the clocks of two computers, so that the delay from one to the other can
//! be measured.

use std::collections::VecDeque;

/// How many answers are remembered. The best one of them counts.
const SAMPLES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    /// What to add to a time on our clock to get the other one's, in microseconds.
    pub micros: i64,
    /// The offset is off by this much at most, in microseconds.
    pub uncertainty: u64,
}

/// Works out the offset from `Ping` and `Pong` messages.
///
/// The way there and the way back are assumed to take the same time. An answer that
/// was held up on one way is wrong by up to half its travel time, so the fastest of the
/// last answers is used.
#[derive(Debug, Default)]
pub struct Clock {
    samples: VecDeque<Offset>,
}

impl Clock {
    /// Adds an answer that arrived at `now` on our clock. The other times are the ones
    /// in the `Pong`. Returns `false` if they make no sense.
    pub fn add(&mut self, sent: u64, received: u64, replied: u64, now: u64) -> bool {
        // These come from the network, and wider numbers cannot overflow.
        let [sent, received, replied, now] = [sent, received, replied, now].map(i128::from);
        let travel = (now - sent) - (replied - received);
        let offset = ((received - sent) + (replied - now)) / 2;
        let (Ok(travel), Ok(micros)) = (u64::try_from(travel), offset.try_into()) else {
            return false;
        };
        if replied < received {
            return false;
        }
        if self.samples.len() == SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(Offset {
            micros,
            uncertainty: travel.div_ceil(2),
        });
        true
    }

    pub fn offset(&self) -> Option<Offset> {
        self.samples
            .iter()
            .min_by_key(|sample| sample.uncertainty)
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fastest_answer_counts() {
        let mut clock = Clock::default();
        assert_eq!(clock.offset(), None);
        // The other clock is 1,000,000 ahead. 400 there and 400 back, 50 to answer.
        assert!(clock.add(5000, 1_005_400, 1_005_450, 5850));
        assert_eq!(
            clock.offset(),
            Some(Offset {
                micros: 1_000_000,
                uncertainty: 400
            })
        );
        // 400 there, but 9400 back.
        assert!(clock.add(20_000, 1_020_400, 1_020_450, 29_850));
        assert_eq!(clock.offset().unwrap().micros, 1_000_000);
        for _ in 0..SAMPLES {
            assert!(clock.add(20_000, 1_020_400, 1_020_450, 29_850));
        }
        assert_eq!(
            clock.offset(),
            Some(Offset {
                micros: 995_500,
                uncertainty: 4900
            })
        );
    }

    #[test]
    fn a_clock_that_is_behind_gives_a_negative_offset() {
        let mut clock = Clock::default();
        assert!(clock.add(1_000_000, 100, 100, 1_000_200));
        assert_eq!(
            clock.offset(),
            Some(Offset {
                micros: -1_000_000,
                uncertainty: 100
            })
        );
    }

    #[test]
    fn impossible_times_are_refused() {
        let mut clock = Clock::default();
        for (sent, received, replied, now) in [
            (10, 5, 4, 20),
            (20, 5, 5, 10),
            (0, 0, u64::MAX, 5),
            (0, u64::MAX, u64::MAX, 5),
            (u64::MAX, 0, 0, u64::MAX),
        ] {
            assert!(
                !clock.add(sent, received, replied, now),
                "{sent} {received} {replied} {now}"
            );
        }
        assert_eq!(clock.offset(), None);
    }
}
