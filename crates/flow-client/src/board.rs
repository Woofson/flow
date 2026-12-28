//! What the window tells the user, besides the picture.

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use flow_decode::{Bar, Card, Kind, Notice, Toast, Tone};

/// Shorter waits do not need a counter.
const COUNT_FROM: u64 = 3;
/// One eighth of a turn of the icon.
const STEP: Duration = Duration::from_millis(125);

/// As in Remote: how long messages stay, come in and go away.
const STAY: Duration = Duration::from_millis(3500);
const COME: Duration = Duration::from_millis(280);
const LEAVE: Duration = Duration::from_millis(220);
/// Long ones take longer to read.
const STAY_LONG: Duration = Duration::from_secs(8);
const LONG: usize = 60;
const MOST: usize = 3;

enum Wait {
    /// Something takes its time. The seconds are counted.
    For {
        title: String,
        text: String,
        since: Duration,
    },
    /// Stays until the window is closed.
    Over { title: String, text: String },
}

struct Message {
    toast: Toast,
    start: Duration,
    end: Duration,
}

#[derive(Default)]
struct Lines {
    wait: Option<Wait>,
    /// The oldest first.
    messages: Vec<Message>,
    bar: Option<Bar>,
    /// There is video to be seen.
    video: bool,
    /// The connection is over, and there is nothing more to say about it.
    ended: bool,
}

/// Written by the connection and read by the thread that draws.
#[derive(Default)]
pub struct Board(Mutex<Lines>);

impl Board {
    fn lines(&self) -> MutexGuard<'_, Lines> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, new: Option<Wait>) {
        let mut lines = self.lines();
        if !lines.ended {
            lines.wait = new;
        }
    }

    /// Says what we wait for since `since`.
    pub fn waiting(&self, title: &str, text: &str, since: Duration) {
        self.put(Some(Wait::For {
            title: title.into(),
            text: text.into(),
            since,
        }));
    }

    /// The connection is over, and `why` has a title and a text for the user. Nothing
    /// that we wait for later replaces this.
    pub fn over(&self, why: Option<(&str, &str)>) {
        let mut lines = self.lines();
        lines.ended = true;
        lines.video = false;
        lines.wait = why.map(|(title, text)| Wait::Over {
            title: title.into(),
            text: text.into(),
        });
    }

    /// Video comes from now on, and takes the place of the logo.
    pub fn has_video(&self) {
        let mut lines = self.lines();
        lines.video = !lines.ended;
    }

    /// Whether there is no video to be seen.
    pub fn is_empty(&self) -> bool {
        !self.lines().video
    }

    /// There is nothing to wait for any more.
    pub fn clear(&self) {
        self.put(None);
    }

    /// Shows a message for a few seconds. The same one again only stays longer.
    pub fn say(&self, tone: Tone, text: &str, now: Duration) {
        self.say_keys(tone, &[], text, now);
    }

    pub fn say_keys(&self, tone: Tone, keys: &'static [&'static str], text: &str, now: Duration) {
        let toast = Toast {
            tone,
            keys,
            text: text.into(),
        };
        let end = now + if text.len() > LONG { STAY_LONG } else { STAY };
        let messages = &mut self.lines().messages;
        messages.retain(|message| now < message.end + LEAVE);
        if let Some(same) = messages.iter_mut().find(|message| message.toast == toast) {
            same.end = end;
            return;
        }
        if messages.len() >= MOST {
            messages.remove(0);
        }
        messages.push(Message {
            toast,
            start: now,
            end,
        });
    }

    /// The toolbar, or nothing if it cannot be seen.
    pub fn put_bar(&self, bar: Option<Bar>) {
        self.lines().bar = bar;
    }

    /// What to show now.
    pub fn notice(&self, now: Duration) -> Notice {
        let mut lines = self.lines();
        lines.messages.retain(|message| now < message.end + LEAVE);
        let card = lines.wait.as_ref().map(|wait| match wait {
            Wait::For { title, text, since } => {
                let time = now.saturating_sub(*since);
                let seconds = time.as_secs();
                let step = time.as_millis() / STEP.as_millis() % 8;
                Card {
                    kind: Kind::Waiting { step: step as u8 },
                    title: title.clone(),
                    text: text.clone(),
                    aside: if seconds < COUNT_FROM {
                        String::new()
                    } else {
                        format!("{seconds} s")
                    },
                }
            }
            Wait::Over { title, text } => Card {
                kind: Kind::Ended,
                title: title.clone(),
                text: text.clone(),
                aside: String::new(),
            },
        });
        let toasts = lines.messages.iter().map(|message| {
            let part = |time: Duration, all: Duration| time.as_secs_f32() / all.as_secs_f32();
            let start = part(now.saturating_sub(message.start), COME).min(1.0);
            let left = 1.0 - part(now.saturating_sub(message.end), LEAVE).min(1.0);
            // Fast at first, and then softer.
            let come = 1.0 - (1.0 - start).powi(3);
            (message.toast.clone(), come.min(left))
        });
        Notice {
            logo: !lines.video,
            stats: None,
            card,
            toasts: toasts.collect(),
            bar: lines.bar.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn long_waits_are_counted_and_the_end_stays() {
        let board = Board::default();
        let card = |at| board.notice(ms(at)).card;
        assert_eq!(card(0), None);
        board.waiting("Connecting", "To a host", ms(10_000));
        let early = card(12_250).unwrap();
        assert_eq!(
            (early.title.as_str(), early.aside.as_str()),
            ("Connecting", "")
        );
        assert_eq!(early.kind, Kind::Waiting { step: 2 });
        assert_eq!(card(14_000).unwrap().aside, "4 s");
        board.clear();
        assert_eq!(card(14_000), None);
        board.has_video();
        assert!(!board.is_empty());
        board.over(Some(("The end", "It broke")));
        // Some of this may still be on its way.
        board.has_video();
        assert!(board.is_empty());
        board.clear();
        board.waiting("Connecting", "Again", ms(21_000));
        assert_eq!(card(99_000).unwrap().title, "The end");
    }

    #[test]
    fn messages_come_and_go() {
        let board = Board::default();
        let seen = |at| -> Vec<(String, f32)> {
            let toasts = board.notice(ms(at)).toasts;
            toasts.into_iter().map(|(t, part)| (t.text, part)).collect()
        };
        board.say(Tone::Info, "one", ms(1000));
        assert_eq!(seen(1000), [("one".into(), 0.0)]);
        assert!(seen(1100)[0].1 > 0.5);
        assert_eq!(seen(1300)[0].1, 1.0);
        // The same one again does not come in again.
        board.say(Tone::Info, "one", ms(3000));
        assert_eq!(seen(6500), [("one".into(), 1.0)]);
        assert!(seen(6650)[0].1 < 0.5);
        assert_eq!(seen(6720), []);

        for text in ["a", "b", "c", "d"] {
            board.say(Tone::Info, text, ms(7000));
        }
        let texts: Vec<_> = seen(8000).into_iter().map(|(text, _)| text).collect();
        assert_eq!(texts, ["b", "c", "d"]);
        board.say(Tone::Info, &"long ".repeat(20), ms(20_000));
        assert_eq!(seen(27_900).len(), 1);
    }
}
