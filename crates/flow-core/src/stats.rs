//! Summaries of measured times.

use std::{collections::VecDeque, fmt, time::Duration};

/// Median, p95, p99 and maximum of a set of times. There is no average on
/// purpose: it hides the slow frames that people notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub median: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub max: Duration,
}

impl Summary {
    /// Exact for times of any length, unlike [`Times`], but all of them have to be kept.
    /// Returns `None` if there are none.
    pub fn of(times: &[Duration]) -> Option<Self> {
        let mut times = times.to_vec();
        times.sort_unstable();
        let max = times.last().copied()?;
        let rank = |percent: usize| {
            times
                .get((times.len() * percent).div_ceil(100) - 1)
                .copied()
        };
        Some(Self {
            median: rank(50)?,
            p95: rank(95)?,
            p99: rank(99)?,
            max,
        })
    }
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

/// Remembers things only for a while, such as the times of the last few seconds.
pub struct Recent<T> {
    keep: Duration,
    /// When the first one of all came.
    start: Option<Duration>,
    entries: VecDeque<(Duration, T)>,
}

/// Far more than needed, so that memory has a limit whatever comes.
const MOST: usize = 10_000;

impl<T: Copy> Recent<T> {
    pub fn new(keep: Duration) -> Self {
        Self {
            keep,
            start: None,
            entries: VecDeque::new(),
        }
    }

    pub fn add(&mut self, now: Duration, entry: T) {
        self.start.get_or_insert(now);
        self.forget(now);
        if self.entries.len() >= MOST {
            self.entries.pop_front();
        }
        self.entries.push_back((now, entry));
    }

    fn forget(&mut self, now: Duration) {
        let old = |at: Duration| now.saturating_sub(at) >= self.keep;
        while self.entries.front().is_some_and(|(at, _)| old(*at)) {
            self.entries.pop_front();
        }
    }

    pub fn all(&mut self, now: Duration) -> impl Iterator<Item = T> {
        self.forget(now);
        self.entries.iter().map(|(_, entry)| *entry)
    }

    /// The time that the entries cover, which is shorter at the beginning.
    pub fn period(&self, now: Duration) -> Duration {
        let start = self.start.unwrap_or(now);
        now.saturating_sub(start).min(self.keep)
    }
}

impl Recent<Duration> {
    /// Returns `None` if there are no times.
    pub fn summary(&mut self, now: Duration) -> Option<Summary> {
        let mut times: Vec<_> = self.all(now).collect();
        times.sort_unstable();
        // Nearest rank, as in `Times`.
        let rank = |percent: usize| times.get((times.len() * percent).div_ceil(100) - 1);
        let max = *times.last()?;
        Some(Summary {
            median: *rank(50)?,
            p95: *rank(95)?,
            p99: *rank(99)?,
            max,
        })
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
    fn long_times_are_exact_if_all_are_kept() {
        assert_eq!(Summary::of(&[]), None);
        let times: Vec<_> = (1..=200).rev().map(Duration::from_millis).collect();
        let ms = Duration::from_millis;
        let wanted = Summary {
            median: ms(100),
            p95: ms(190),
            p99: ms(198),
            max: ms(200),
        };
        assert_eq!(Summary::of(&times), Some(wanted));
        assert_eq!(Summary::of(&times[..1]).map(|s| s.median), Some(ms(200)));
    }

    #[test]
    fn ranks_are_exact() {
        let s = of((1..=100).rev().map(|n| Duration::from_micros(n * 100))).unwrap();
        let micros = [s.median, s.p95, s.p99, s.max].map(|d| d.as_micros());
        assert_eq!(micros, [5000, 9500, 9900, 10_000]);
    }

    #[test]
    fn old_times_are_forgotten() {
        let ms = Duration::from_millis;
        let mut recent = Recent::new(ms(1000));
        assert_eq!(recent.summary(ms(0)), None);
        assert_eq!(recent.period(ms(500)), ms(0));
        (1..=200).for_each(|n| recent.add(ms(n * 10), ms(n)));
        // Those from 1010 to 2000 are left, which are 101 to 200.
        let s = recent.summary(ms(2000)).unwrap();
        assert_eq!(
            [s.median, s.p95, s.p99, s.max],
            [150, 195, 199, 200].map(ms)
        );
        assert_eq!(recent.all(ms(2000)).count(), 100);
        assert_eq!(recent.period(ms(2000)), ms(1000));
        assert_eq!(recent.period(ms(410)), ms(400));
        assert_eq!(recent.summary(ms(9000)), None);
        (0..20_000).for_each(|_| recent.add(ms(9000), ms(1)));
        assert_eq!(recent.all(ms(9000)).count(), MOST);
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
