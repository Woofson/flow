//! Measures how long it takes from a key press until its result is on this screen.
//!
//! The host shows a test picture with a spot that changes between black and white with
//! every press. We press the key, and look for the change in what we draw.

use std::{
    error::Error,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use flow_core::{input::Hands, key_test::KEY, stats::Summary};

use crate::{say, system::now};

/// How long the host may take to show the test picture.
const START: Duration = Duration::from_secs(15);
/// After this long, a press counts as lost.
const LOST: Duration = Duration::from_secs(1);
/// So many lost ones at the beginning mean that the host does not take part.
const NEVER: u32 = 3;
const HELD: Duration = Duration::from_millis(30);
/// From one answer to the next press, at least. The delay must not depend on when the
/// screens refresh, so up to `SPREAD` is added, evenly spread.
const APART: Duration = Duration::from_millis(80);
const SPREAD: Duration = Duration::from_millis(50);

#[derive(Default)]
struct State {
    /// Whether the spot is white. Unknown until the first picture.
    white: Option<bool>,
    /// When the key went down, until the answer.
    pressed: Option<Duration>,
    answers: u32,
    lost: u32,
    /// From the press until it is drawn here.
    total: Vec<Duration>,
    /// From the press until it is shown on the host.
    there: Vec<Duration>,
    /// From being shown on the host until it is drawn here.
    back: Vec<Duration>,
}

pub struct KeyTest {
    presses: u32,
    state: Mutex<State>,
    news: Condvar,
}

impl KeyTest {
    pub fn new(presses: u32) -> Self {
        Self {
            presses,
            state: Mutex::default(),
            news: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A picture was drawn at `at`, and its spot is this bright, from 0 to 255. `delay` is
    /// how long ago the host showed it.
    pub fn drawn(&self, brightness: u8, at: Duration, delay: Option<Duration>) {
        if self.state().drawn(brightness, at, delay) {
            self.news.notify_all();
        }
    }

    /// Presses the key again and again, and says how long the answers took. Needs a thread
    /// of its own.
    pub fn run(&self, hands: &Hands) -> Result<(), Box<dyn Error>> {
        let state = self.state();
        let wait = |state, limit, more: fn(&mut State) -> bool| {
            let result = self.news.wait_timeout_while(state, limit, more);
            result.unwrap_or_else(PoisonError::into_inner).0
        };
        let state = wait(state, START, |s| s.white.is_none());
        if state.white.is_none() {
            return Err("the window cannot be read, so there is nothing to measure".into());
        }
        drop(state);
        // The first pictures of a stream are slower.
        thread::sleep(Duration::from_secs(2));
        say(&format!("pressing a key {} times", self.presses));
        for number in 0..self.presses {
            // Before the key, because the answer must never be earlier than the question.
            self.state().pressed = Some(now());
            hands.key(KEY, true);
            thread::sleep(HELD);
            hands.key(KEY, false);
            let mut state = wait(self.state(), LOST, |s| s.pressed.is_some());
            let lost = state.pressed.take().is_some();
            state.lost += u32::from(lost);
            if state.answers == 0 && state.lost >= NEVER {
                let text = "the picture does not answer. The host has to run with --test-picture \
                            and --key-test";
                return Err(text.into());
            }
            drop(state);
            // A late answer must not count for the next press.
            thread::sleep(pause(number) + if lost { LOST } else { Duration::ZERO });
        }
        self.state().print();
        Ok(())
    }
}

impl State {
    /// Returns whether something has changed.
    fn drawn(&mut self, brightness: u8, at: Duration, delay: Option<Duration>) -> bool {
        // In between, video can have any shade for a moment.
        let white = match brightness {
            0..64 => false,
            192.. => true,
            _ => return false,
        };
        let before = self.white.replace(white);
        if before == Some(white) {
            return false;
        }
        if before.is_some()
            && let Some(pressed) = self.pressed.take()
        {
            let total = at.saturating_sub(pressed);
            self.answers += 1;
            self.total.push(total);
            if let Some(delay) = delay {
                self.there.push(total.saturating_sub(delay));
                self.back.push(delay);
            }
        }
        true
    }

    fn print(&self) {
        let (answers, lost) = (self.answers, self.lost);
        say(&format!("{answers} presses answered, {lost} lost"));
        for (name, times) in [
            ("key press to drawn here", &self.total),
            ("key press to shown on the host", &self.there),
            ("shown on the host to drawn here", &self.back),
        ] {
            if let Some(summary) = Summary::of(times) {
                say(&format!("{name}: {summary}"));
            }
        }
    }
}

/// Multiples of the golden ratio spread evenly, however many there are.
fn pause(number: u32) -> Duration {
    const GOLDEN: f64 = 0.618_033_988_749_895;
    APART + SPREAD.mul_f64((f64::from(number) * GOLDEN).fract())
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn only_the_change_after_a_press_counts() {
        let mut state = State::default();
        // The first picture says only how it was before.
        assert!(state.drawn(255, ms(10), None));
        state.pressed = Some(ms(20));
        assert!(!state.drawn(250, ms(25), Some(ms(15))));
        assert!(!state.drawn(128, ms(33), Some(ms(15))));
        assert!(state.drawn(3, ms(41), Some(ms(15))));
        assert!(!state.drawn(0, ms(50), Some(ms(15))));
        // Nobody pressed anything.
        assert!(state.drawn(255, ms(60), Some(ms(15))));
        assert_eq!(state.answers, 1);
        let median = |times: &[Duration]| Summary::of(times).map(|s| s.median);
        assert_eq!(median(&state.total), Some(ms(21)));
        assert_eq!(median(&state.there), Some(ms(6)));
        assert_eq!(median(&state.back), Some(ms(15)));
    }

    #[test]
    fn presses_fall_everywhere_between_two_refreshes() {
        for refresh in [1.0 / 60.0, 1.0 / 120.0, 1.0 / 240.0] {
            let mut parts = [0; 10];
            for number in 0..300 {
                let phase = (pause(number).as_secs_f64() / refresh).fract();
                parts[(phase * 10.0) as usize] += 1;
            }
            assert!(parts.iter().all(|n| (15..=45).contains(n)), "{parts:?}");
        }
    }
}
