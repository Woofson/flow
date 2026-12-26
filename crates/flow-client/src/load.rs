//! Notices when this computer cannot show every picture, and when it could show more.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// How long each look at the pictures takes.
const LOOK: Duration = Duration::from_secs(1);
/// So many bad ones in a row are more than a hiccup.
const TOO_MANY: u32 = 2;
/// Fewer pictures than this in one look say nothing.
const FEW: u32 = 10;
/// The host answers at once. If it does not, it is too old to know the question.
const ANSWER: Duration = Duration::from_secs(1);
/// Fewer pictures per second than this do not look like movement any more.
const SLOWEST: u16 = 24;
/// Drawing never takes this long, unless the desktop holds us up.
const HELD_UP: Duration = Duration::from_millis(30);
/// There has to be room for this long before more pictures are asked for. Doubled
/// every time that it was too much after all.
const PATIENCE: Duration = Duration::from_secs(10);
const MOST_PATIENCE: Duration = Duration::from_secs(300);
/// If it goes wrong this soon after asking for more, that was too much.
const TRIAL: Duration = Duration::from_secs(20);

/// Parts of the time, in percent. Busier than this and pictures left out: too slow.
const BUSY: u32 = 70;
/// With twice as many pictures, it may become this busy.
const ROOM: u32 = 75;
/// The same if decoding and drawing overlap. They count as one after the other, so all of
/// the time is not the limit yet.
const ROOM_OVERLAPPING: u32 = 110;

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// The host should send one of this many pictures.
    Ask(u16),
    /// Nothing more can be done about it here.
    Cannot,
}

/// Written by the connection and the thread that shows video. That thread also asks
/// what to do.
#[derive(Default)]
pub struct Load(Mutex<State>);

struct State {
    refresh_hz: u16,
    /// The host sends one of this many pictures.
    every: u16,
    asked: Option<Duration>,
    deaf: bool,
    room_ends: u32,
    /// About the look that goes on now.
    since: Duration,
    arrived: u32,
    late: u32,
    busy: Duration,
    held_up: bool,
    /// Bad looks in a row.
    bad: u32,
    /// For how long there has been room.
    room: Duration,
    patience: Duration,
    /// When more pictures were asked for.
    raised: Option<Duration>,
    /// How busy we were in the last look, in percent.
    percent: u32,
}

impl Default for State {
    fn default() -> Self {
        Self {
            refresh_hz: 0,
            every: 1,
            asked: None,
            deaf: false,
            room_ends: ROOM,
            since: Duration::ZERO,
            arrived: 0,
            late: 0,
            busy: Duration::ZERO,
            held_up: false,
            bad: 0,
            room: Duration::ZERO,
            patience: PATIENCE,
            raised: None,
            percent: 0,
        }
    }
}

impl State {
    fn look_again(&mut self, now: Duration) {
        self.since = now;
        (self.arrived, self.late) = (0, 0);
        self.busy = Duration::ZERO;
        self.held_up = false;
    }
}

impl Load {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn started(&self, refresh_hz: u16, now: Duration) {
        let mut state = self.state();
        state.refresh_hz = refresh_hz;
        state.look_again(now);
    }

    /// Whether the next picture is decoded while one is drawn.
    pub fn overlaps(&self, overlaps: bool) {
        self.state().room_ends = if overlaps { ROOM_OVERLAPPING } else { ROOM };
    }

    /// How many pictures the host sends per second at most.
    pub fn rate(&self) -> u16 {
        let state = self.state();
        state.refresh_hz / state.every
    }

    pub fn arrived(&self) {
        self.state().arrived += 1;
    }

    /// A picture was left out because there was no time for it.
    pub fn late(&self) {
        self.state().late += 1;
    }

    /// Decoding and drawing took from `start` to `end`. The drawing began at `drawing`.
    pub fn worked(&self, start: Duration, drawing: Duration, end: Duration) {
        let mut state = self.state();
        state.busy += end.saturating_sub(start);
        state.held_up |= end.saturating_sub(drawing) >= HELD_UP;
    }

    /// The desktop did not take a picture, so this look says nothing about us.
    pub fn held_up(&self) {
        self.state().held_up = true;
    }

    /// The host has said that it sends one of `every` pictures now. Returns how many per
    /// second that were and are, if it is a change.
    pub fn answered(&self, every: u16, now: Duration) -> Option<(u16, u16)> {
        let mut state = self.state();
        // It may have come late, but this host does know the question.
        (state.asked, state.deaf) = (None, false);
        let every = every.max(1);
        let before = std::mem::replace(&mut state.every, every);
        state.look_again(now);
        (before != every).then(|| (state.refresh_hz / before, state.refresh_hz / every))
    }

    /// How busy this computer was a moment ago, in percent.
    pub fn percent(&self) -> u32 {
        self.state().percent
    }

    /// Call this often. Says what to do now, if anything.
    pub fn step(&self, now: Duration) -> Option<Step> {
        let mut guard = self.state();
        let state = &mut *guard;
        if let Some(asked) = state.asked {
            if now.saturating_sub(asked) < ANSWER {
                return None;
            }
            (state.asked, state.deaf) = (None, true);
        }
        let time = now.saturating_sub(state.since);
        if time < LOOK || state.refresh_hz == 0 {
            return None;
        }
        let (arrived, late, held_up) = (state.arrived, state.late, state.held_up);
        let percent = (state.busy.as_secs_f64() * 100.0 / time.as_secs_f64()) as u32;
        state.look_again(now);
        if held_up {
            (state.bad, state.room) = (0, Duration::ZERO);
            return None;
        }
        if arrived < FEW {
            return None;
        }
        state.percent = percent;
        if late * 10 >= arrived && percent >= BUSY {
            state.room = Duration::ZERO;
            state.bad += 1;
            if state.bad < TOO_MANY {
                return None;
            }
            state.bad = 0;
            let next = state.every.saturating_mul(2);
            if state.deaf || state.refresh_hz / next < SLOWEST {
                return Some(Step::Cannot);
            }
            if let Some(raised) = state.raised.take()
                && now.saturating_sub(raised) < TRIAL
            {
                state.patience = (state.patience * 2).min(MOST_PATIENCE);
            }
            state.asked = Some(now);
            return Some(Step::Ask(next));
        }
        state.bad = 0;
        if state
            .raised
            .is_some_and(|raised| now.saturating_sub(raised) >= TRIAL)
        {
            (state.raised, state.patience) = (None, PATIENCE);
        }
        // Less than the host may send says nothing about more than that.
        let full = f64::from(arrived) / time.as_secs_f64()
            >= f64::from(state.refresh_hz / state.every) * 0.75;
        if state.every == 1
            || state.deaf
            || !full
            || late * 50 > arrived
            || percent * 2 > state.room_ends
        {
            state.room = Duration::ZERO;
            return None;
        }
        state.room += time;
        if state.room < state.patience {
            return None;
        }
        state.room = Duration::ZERO;
        state.raised = Some(now);
        state.asked = Some(now);
        Some(Step::Ask(state.every / 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer that needs `cost` for each picture of a 120 Hz screen.
    struct Pretend {
        load: Load,
        now: Duration,
        cost: Duration,
        every: u16,
        answers: bool,
    }

    impl Pretend {
        fn new(cost: u64) -> Self {
            let load = Load::default();
            load.started(120, Duration::ZERO);
            Self {
                load,
                now: Duration::ZERO,
                cost: Duration::from_micros(cost),
                every: 1,
                answers: true,
            }
        }

        /// What it asked for, and after how many seconds.
        fn run(&mut self, seconds: u64) -> Vec<(u64, Step)> {
            let start = self.now;
            let mut steps = Vec::new();
            let mut free = self.now;
            while self.now < start + Duration::from_secs(seconds) {
                self.now += Duration::from_secs(1) / 120 * self.every.into();
                self.load.arrived();
                if free > self.now {
                    self.load.late();
                } else {
                    free = self.now + self.cost;
                    self.load.worked(self.now, free, free);
                }
                if let Some(step) = self.load.step(self.now) {
                    if let Step::Ask(every) = step
                        && self.answers
                    {
                        self.every = every;
                        self.load.answered(every, self.now);
                    }
                    steps.push(((self.now - start).as_secs(), step));
                }
            }
            steps
        }
    }

    #[test]
    fn a_fast_computer_gets_every_picture() {
        assert_eq!(Pretend::new(3000).run(60), []);
    }

    #[test]
    fn a_slow_computer_gets_every_second_picture_and_stays_there() {
        let mut slow = Pretend::new(12_000);
        assert_eq!(slow.run(600), [(2, Step::Ask(2))]);
        assert_eq!(slow.load.percent(), 72);
        // Too slow even for that.
        slow.cost = Duration::from_millis(25);
        assert_eq!(slow.run(5)[0].1, Step::Ask(4));
        // Half of 30 per second would not look like movement.
        slow.cost = Duration::from_millis(50);
        let steps = slow.run(20);
        assert!(steps.len() > 5 && steps.iter().all(|(_, step)| *step == Step::Cannot));
    }

    #[test]
    fn more_is_asked_for_when_there_is_room_again() {
        let mut pretend = Pretend::new(12_000);
        assert_eq!(pretend.run(5).len(), 1);
        pretend.cost = Duration::from_micros(3000);
        let steps = pretend.run(60);
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!((9..=12).contains(&steps[0].0) && steps[0].1 == Step::Ask(1));
    }

    #[test]
    fn overlapping_leaves_more_room() {
        // 8 ms for each picture is half of the time at 60 per second.
        let more = |overlaps| {
            let mut pretend = Pretend::new(12_000);
            pretend.load.overlaps(overlaps);
            pretend.run(5);
            pretend.cost = Duration::from_millis(8);
            pretend.run(15).len()
        };
        assert_eq!((more(false), more(true)), (0, 1));
    }

    #[test]
    fn tries_that_fail_become_rare() {
        let mut pretend = Pretend::new(12_000);
        pretend.run(5);
        let mut tries = 0;
        for _ in 0..600 {
            // Has room with half of the pictures, but never with all of them.
            pretend.cost = Duration::from_micros(if pretend.every == 1 { 12_000 } else { 3000 });
            let steps = pretend.run(1);
            tries += steps.iter().filter(|(_, s)| *s == Step::Ask(1)).count();
        }
        assert!((3..=6).contains(&tries), "{tries}");
    }

    #[test]
    fn an_old_host_is_asked_once() {
        let mut pretend = Pretend::new(12_000);
        pretend.answers = false;
        let steps = pretend.run(20);
        assert_eq!(steps[0].1, Step::Ask(2));
        assert!(steps.len() > 5);
        assert!(steps[1..].iter().all(|(_, step)| *step == Step::Cannot));
    }

    #[test]
    fn a_late_answer_still_counts() {
        let mut slow = Pretend::new(12_000);
        slow.answers = false;
        assert_eq!(slow.run(4)[0].1, Step::Ask(2));
        // The answer comes after we gave up on it.
        (slow.answers, slow.every) = (true, 2);
        slow.load.answered(2, slow.now);
        slow.cost = Duration::from_millis(3);
        let steps = slow.run(15);
        assert!(matches!(steps[..], [(_, Step::Ask(1))]), "{steps:?}");
    }

    #[test]
    fn a_desktop_that_holds_us_up_is_not_our_fault() {
        let load = Load::default();
        load.started(120, Duration::ZERO);
        for n in 1..1000 {
            let now = Duration::from_millis(n * 100);
            for _ in 0..12 {
                load.arrived();
            }
            (0..11).for_each(|_| load.late());
            load.worked(now - Duration::from_millis(99), now - HELD_UP, now);
            assert_eq!(load.step(now), None);
        }
    }

    #[test]
    fn a_slow_network_is_not_our_fault() {
        let load = Load::default();
        load.started(120, Duration::ZERO);
        for n in 1..1000 {
            // Two at once, and the first one is not shown. That is hardly any work.
            let now = Duration::from_millis(n * 16);
            (0..2).for_each(|_| load.arrived());
            load.late();
            load.worked(now, now, now + Duration::from_millis(4));
            assert_eq!(load.step(now), None);
        }
    }
}
