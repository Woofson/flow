//! A hand-over point between two threads that only keeps the newest item.

use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// Holds at most one item. A new item replaces one that was not taken yet, so
/// a slow receiver gets fresh items instead of a growing queue.
pub struct Latest<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

struct State<T> {
    item: Option<T>,
    replaced: u64,
    closed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Taken<T> {
    Item(T),
    /// Nothing arrived in time.
    Empty,
    /// The sender is finished and nothing is left.
    Closed,
}

impl<T> Default for Latest<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                item: None,
                replaced: 0,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }
}

impl<T> Latest<T> {
    fn state(&self) -> MutexGuard<'_, State<T>> {
        // No code that can panic runs under the lock, so the state is valid.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// After closing, this drops the item.
    pub fn put(&self, item: T) {
        let old = {
            let mut state = self.state();
            if state.closed {
                drop(state);
                return;
            }
            let old = state.item.replace(item);
            state.replaced += u64::from(old.is_some());
            old
        };
        self.changed.notify_one();
        // Outside the lock, because dropping an item may run any code.
        drop(old);
    }

    pub fn take(&self, timeout: Duration) -> Taken<T> {
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.state(), timeout, |s| s.item.is_none() && !s.closed)
            .unwrap_or_else(PoisonError::into_inner);
        match state.item.take() {
            Some(item) => Taken::Item(item),
            None if state.closed => Taken::Closed,
            None => Taken::Empty,
        }
    }

    /// Says that no more items will come.
    pub fn close(&self) {
        self.state().closed = true;
        self.changed.notify_all();
    }

    /// How many items were replaced before anyone took them.
    pub fn replaced(&self) -> u64 {
        self.state().replaced
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use super::*;

    const NOW: Duration = Duration::ZERO;

    #[test]
    fn only_the_newest_item_is_kept() {
        let slot = Latest::default();
        assert_eq!(slot.take(NOW), Taken::Empty);
        for n in 1..=3 {
            slot.put(n);
        }
        assert_eq!(slot.take(NOW), Taken::Item(3));
        assert_eq!(slot.take(NOW), Taken::Empty);
        assert_eq!(slot.replaced(), 2);
    }

    #[test]
    fn the_last_item_survives_closing() {
        let slot = Latest::default();
        slot.put(1);
        slot.close();
        assert_eq!(slot.take(NOW), Taken::Item(1));
        assert_eq!(slot.take(NOW), Taken::Closed);
    }

    #[test]
    fn nothing_gets_in_after_closing() {
        let slot = Latest::default();
        slot.close();
        slot.put(1);
        assert_eq!(slot.take(NOW), Taken::Closed);
    }

    #[test]
    fn a_waiting_receiver_wakes_up() {
        let slot = Arc::new(Latest::default());
        let sender = slot.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            sender.put(7);
        });
        assert_eq!(slot.take(Duration::from_secs(10)), Taken::Item(7));
        thread.join().unwrap();
    }
}
