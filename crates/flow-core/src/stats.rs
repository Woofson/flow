//! Summaries of measured times.

use std::{fmt, time::Duration};

/// Median, p95, p99 and maximum of a set of times. There is no average on
/// purpose: it hides the slow frames that people notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub median: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub max: Duration,
}

/// Collects times in a fixed amount of memory, however long the run is.
///
/// Times are kept to the microsecond, rounded up, so a summary never looks
/// better than the truth. From 50 ms on, only the longest one is exact.
pub struct Times {
    counts: Vec<u32>,
    total: u64,
    max: Duration,
}

const BUCKETS: usize = 50_000;

impl Default for Times {
    fn default() -> Self {
        Self {
            counts: vec![0; BUCKETS],
            total: 0,
            max: Duration::ZERO,
        }
    }
}

impl Times {
    pub fn add(&mut self, time: Duration) {
        let micros = time.as_nanos().div_ceil(1000);
        if let Some(count) = usize::try_from(micros)
            .ok()
            .and_then(|m| self.counts.get_mut(m))
        {
            *count = count.saturating_add(1);
        }
        self.total += 1;
        self.max = self.max.max(time);
    }

    /// Returns `None` if there are no times.
    pub fn summary(&self) -> Option<Summary> {
        if self.total == 0 {
            return None;
        }
        Some(Summary {
            median: self.rank(50),
            p95: self.rank(95),
            p99: self.rank(99),
            max: self.max,
        })
    }

    /// Nearest rank: the smallest time that covers this share of all times.
    fn rank(&self, percent: u64) -> Duration {
        let wanted = (self.total * percent).div_ceil(100);
        let mut seen = 0;
        for (micros, count) in self.counts.iter().enumerate() {
            seen += u64::from(*count);
            if seen >= wanted {
                return Duration::from_micros(micros as u64).min(self.max);
            }
        }
        self.max
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        write!(
            f,
            "median {:.3} ms, p95 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
            ms(self.median),
            ms(self.p95),
            ms(self.p99),
            ms(self.max)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(times: impl IntoIterator<Item = Duration>) -> Option<Summary> {
        let mut all = Times::default();
        times.into_iter().for_each(|t| all.add(t));
        all.summary()
    }

    #[test]
    fn ranks_are_exact() {
        let s = of((1..=100).rev().map(|n| Duration::from_micros(n * 100))).unwrap();
        let micros = [s.median, s.p95, s.p99, s.max].map(|d| d.as_micros());
        assert_eq!(micros, [5000, 9500, 9900, 10_000]);
    }

    #[test]
    fn small_sets_work() {
        assert_eq!(of([]), None);
        let one = Duration::from_nanos(1500);
        assert_eq!(of([one]).unwrap().median, one);
        assert_eq!(of([Duration::ZERO]).unwrap().p99, Duration::ZERO);
    }

    #[test]
    fn long_times_count_as_the_longest() {
        let (short, long) = (Duration::from_millis(1), Duration::from_secs(2));
        let s = of([short, short, short, long]).unwrap();
        assert_eq!((s.median, s.p95, s.max), (short, long, long));
    }
}
