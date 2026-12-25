//! What the window tells the user, besides the picture.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// Shorter waits do not need a counter.
const COUNT_FROM: u64 = 3;

enum Line {
    /// Something takes its time. The seconds are counted.
    Waiting(String, Duration),
    /// Goes away by itself at this time.
    Until(String, Duration),
    /// Stays until the window is closed.
    Final(String),
}

/// Written by the connection and read by the thread that draws.
#[derive(Default)]
pub struct Board(Mutex<Option<Line>>);

impl Board {
    fn line(&self) -> MutexGuard<'_, Option<Line>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, new: Option<Line>) {
        let mut line = self.line();
        if !matches!(*line, Some(Line::Final(_))) {
            *line = new;
        }
    }

    /// Says what we wait for since `since`.
    pub fn waiting(&self, text: String, since: Duration) {
        self.put(Some(Line::Waiting(text, since)));
    }

    pub fn until(&self, text: String, end: Duration) {
        self.put(Some(Line::Until(text, end)));
    }

    /// Nothing written later replaces this.
    pub fn last(&self, text: String) {
        self.put(Some(Line::Final(text)));
    }

    pub fn clear(&self) {
        self.put(None);
    }

    /// What to show now.
    pub fn text(&self, now: Duration) -> Option<String> {
        match self.line().as_ref()? {
            Line::Waiting(text, since) => {
                let seconds = now.saturating_sub(*since).as_secs();
                Some(if seconds < COUNT_FROM {
                    text.clone()
                } else {
                    format!("{text} ({seconds} s)")
                })
            }
            Line::Until(text, end) => (now < *end).then(|| text.clone()),
            Line::Final(text) => Some(text.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn long_waits_are_counted_and_short_notes_go_away() {
        let board = Board::default();
        assert_eq!(board.text(s(1)), None);
        board.waiting("Connecting".into(), s(10));
        assert_eq!(board.text(s(12)).unwrap(), "Connecting");
        assert_eq!(board.text(s(14)).unwrap(), "Connecting (4 s)");
        board.until("A key".into(), s(20));
        assert_eq!(board.text(s(19)).unwrap(), "A key");
        assert_eq!(board.text(s(20)), None);
        board.last("The end".into());
        board.clear();
        board.waiting("Connecting".into(), s(21));
        assert_eq!(board.text(s(99)).unwrap(), "The end");
    }
}
