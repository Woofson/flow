//! What is copied on one side can be pasted on the other: who hears what, and when.
//!
//! The host tells at once what somebody copies there during the session. The client only
//! tells while its window is in use: what the user copies for other programs stays on that
//! computer until then. No text ever gets into a log.

use std::{
    convert::Infallible,
    sync::{Mutex, MutexGuard, PoisonError},
};

use flow_proto::clipboard::{Clip, Copied, Text};
use tokio::sync::watch;

use crate::connection::{Datagrams, Error};

/// The text that came from the other side last, while nothing else was copied here. It does not
/// go back: if both sides are the same computer, or a program copies everything once more, it
/// would be sent back and forth for ever.
#[derive(Default)]
pub(crate) struct Common(Mutex<Option<Text>>);

impl Common {
    /// Somebody has copied this here, or something that is no text. Returns what the other
    /// side has to hear.
    pub fn copied(&self, copied: Option<Copied>) -> Option<Copied> {
        let mut common = lock(&self.0);
        if let (Some(old), Some(Copied::Text(new))) = (&*common, &copied)
            && is_same(old, new)
        {
            return None;
        }
        *common = None;
        copied
    }

    /// The other side has copied this.
    pub fn arrived(&self, text: &Text) {
        *lock(&self.0) = Some(text.clone());
    }
}

/// Windows writes the ends of lines in its own way.
fn is_same(one: &Text, other: &Text) -> bool {
    let plain = |text: &Text| text.as_str().replace("\r\n", "\n");
    one == other || plain(one) == plain(other)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The client's side.
pub struct Sharing {
    state: Mutex<State>,
    common: Common,
    texts: watch::Sender<Option<Text>>,
    wanted: watch::Sender<bool>,
}

struct State {
    /// The user has not switched this off.
    on: bool,
    /// The window is in use.
    focused: bool,
    /// What was copied while it was not.
    waiting: Option<Copied>,
}

/// The text is too long for the host, and the user should know that.
#[derive(Debug, PartialEq, Eq)]
pub struct TooLong;

impl Sharing {
    pub fn new(on: bool) -> Self {
        Self {
            state: Mutex::new(State {
                on,
                focused: false,
                waiting: None,
            }),
            common: Common::default(),
            texts: watch::Sender::new(None),
            wanted: watch::Sender::new(on),
        }
    }

    pub fn is_on(&self) -> bool {
        lock(&self.state).on
    }

    /// The user wants this, or not any more. What was copied before stays here.
    pub fn switch(&self, on: bool) {
        let mut state = lock(&self.state);
        if state.on != on {
            state.on = on;
            state.waiting = None;
            self.wanted.send_replace(on);
        }
    }

    /// The window is in use from now on, or not any more.
    pub fn focus(&self, focused: bool) -> Result<(), TooLong> {
        let mut state = lock(&self.state);
        state.focused = focused;
        self.pass_on(&mut state)
    }

    /// Somebody has copied this on the client, or something that is no text.
    pub fn copied(&self, copied: Option<Copied>) -> Result<(), TooLong> {
        let mut state = lock(&self.state);
        if state.on {
            state.waiting = self.common.copied(copied);
        }
        self.pass_on(&mut state)
    }

    /// The host has copied this. Returns whether it may be pasted here.
    pub fn arrived(&self, text: &Text) -> bool {
        let mut state = lock(&self.state);
        if state.on {
            self.common.arrived(text);
            // It takes the place of what was copied here before.
            state.waiting = None;
        }
        state.on
    }

    fn pass_on(&self, state: &mut State) -> Result<(), TooLong> {
        if !state.focused {
            return Ok(());
        }
        match state.waiting.take() {
            Some(Copied::Text(text)) => drop(self.texts.send_replace(Some(text))),
            Some(Copied::TooLong) => return Err(TooLong),
            None => {}
        }
        Ok(())
    }

    /// Exchanges the texts with a host that has offered this, until the connection ends.
    /// `arrived` hears what the host has copied, and must return quickly.
    pub async fn run(&self, datagrams: &Datagrams, mut arrived: impl FnMut(Copied)) -> Error {
        let run = async {
            let (mut sender, mut receiver) = datagrams.open_clips().await?;
            let mut wanted = self.wanted.subscribe();
            let mut texts = self.texts.subscribe();
            // What was copied before the connection was there.
            texts.mark_changed();
            let first = *wanted.borrow_and_update();
            sender.send(&Clip::Wanted(first)).await?;
            let send = async {
                loop {
                    let clip = tokio::select! {
                        Ok(()) = wanted.changed() => Clip::Wanted(*wanted.borrow_and_update()),
                        Ok(()) = texts.changed() => match &*texts.borrow_and_update() {
                            Some(text) => Clip::Copied(Copied::Text(text.clone())),
                            None => continue,
                        },
                    };
                    sender.send(&clip).await?;
                }
            };
            let receive = async {
                loop {
                    if let Clip::Copied(copied) = receiver.next().await? {
                        arrived(copied);
                    }
                }
            };
            // Each goes on while the other one waits for the network.
            tokio::select! {
                end = send => end,
                end = receive => end,
            }
        };
        let result: Result<Infallible, Error> = run.await;
        let Err(error) = result;
        error
    }
}

/// The network part of a host with a client that may have this. Gives `pasted` what the client
/// has copied, and sends the newest of `copied`, until the connection ends.
pub(crate) async fn serve(
    datagrams: &Datagrams,
    mut copied: watch::Receiver<Option<Copied>>,
    pasted: impl Fn(Text),
) -> Result<(), Error> {
    let (mut sender, mut receiver) = datagrams.accept_clips().await?;
    let (wants, mut wanted) = watch::channel(false);
    let send = async {
        loop {
            if copied.changed().await.is_err() {
                // The session is about to end.
                return Ok(());
            }
            let newest = copied.borrow_and_update().clone();
            if let Some(newest) = newest.filter(|_| *wanted.borrow_and_update()) {
                sender.send(&Clip::Copied(newest)).await?;
            }
        }
    };
    let receive = async {
        loop {
            match receiver.next().await? {
                Clip::Copied(Copied::Text(text)) => pasted(text),
                Clip::Wanted(wanted) => drop(wants.send_replace(wanted)),
                Clip::Copied(Copied::TooLong) | Clip::Unknown(_) => {}
            }
        }
    };
    // Each goes on while the other one waits for the network.
    tokio::select! {
        end = send => end,
        end = receive => end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Option<Copied> {
        Copied::new(text.into())
    }

    fn arrived(sharing: &Sharing, new: &str) -> bool {
        match text(new) {
            Some(Copied::Text(text)) => sharing.arrived(&text),
            _ => unreachable!(),
        }
    }

    fn sent(sharing: &Sharing) -> Option<String> {
        let text = sharing.texts.borrow().clone();
        text.map(|text| text.as_str().to_owned())
    }

    #[test]
    fn a_text_stays_here_until_the_window_is_used() {
        let sharing = Sharing::new(true);
        for one in ["for another program", "the last one"] {
            sharing.copied(text(one)).unwrap();
            assert_eq!(sent(&sharing), None);
        }
        sharing.focus(true).unwrap();
        assert_eq!(sent(&sharing).as_deref(), Some("the last one"));
        sharing.copied(text("at once")).unwrap();
        assert_eq!(sent(&sharing).as_deref(), Some("at once"));
        // Something else has taken the place of this one, such as a picture or a password.
        sharing.focus(false).unwrap();
        sharing.copied(text("gone")).unwrap();
        sharing.copied(None).unwrap();
        sharing.focus(true).unwrap();
        assert_eq!(sent(&sharing).as_deref(), Some("at once"));
    }

    #[test]
    fn the_user_hears_about_a_long_text_when_it_matters() {
        let sharing = Sharing::new(true);
        sharing.copied(Some(Copied::TooLong)).unwrap();
        assert_eq!(sharing.focus(true), Err(TooLong));
        // Once is enough.
        sharing.focus(false).unwrap();
        sharing.focus(true).unwrap();
        assert_eq!(sharing.copied(Some(Copied::TooLong)), Err(TooLong));
        sharing.switch(false);
        sharing.copied(Some(Copied::TooLong)).unwrap();
    }

    #[test]
    fn nothing_goes_either_way_while_it_is_off() {
        let sharing = Sharing::new(true);
        sharing.copied(text("before")).unwrap();
        sharing.switch(false);
        sharing.copied(text("during")).unwrap();
        sharing.focus(true).unwrap();
        assert!(!arrived(&sharing, "from the host"));
        sharing.switch(true);
        sharing.focus(true).unwrap();
        assert_eq!(sent(&sharing), None);
        sharing.copied(text("after")).unwrap();
        assert_eq!(sent(&sharing).as_deref(), Some("after"));
        assert!(arrived(&sharing, "from the host"));
    }

    #[test]
    fn a_text_does_not_go_back_to_where_it_came_from() {
        let sharing = Sharing::new(true);
        sharing.focus(true).unwrap();
        assert!(arrived(&sharing, "one\r\ntwo"));
        sharing.copied(text("one\ntwo")).unwrap();
        assert_eq!(sent(&sharing), None);
        // The host has something else meanwhile, so this is new there.
        sharing.copied(text("three")).unwrap();
        sharing.copied(text("one\ntwo")).unwrap();
        assert_eq!(sent(&sharing).as_deref(), Some("one\ntwo"));
        // And what the host copies takes the place of what waits here.
        sharing.focus(false).unwrap();
        sharing.copied(text("older")).unwrap();
        assert!(arrived(&sharing, "newer"));
        sharing.focus(true).unwrap();
        assert_eq!(sent(&sharing).as_deref(), Some("one\ntwo"));
    }

    #[test]
    fn copying_something_again_sends_it_again() {
        let common = Common::default();
        // The other side may not have wanted it the first time.
        assert!(common.copied(text("a")).is_some());
        assert!(common.copied(text("a")).is_some());
        let Some(Copied::Text(a)) = text("a") else {
            unreachable!();
        };
        common.arrived(&a);
        assert!(common.copied(text("a")).is_none());
        assert!(common.copied(text("a")).is_none());
        assert!(common.copied(None).is_none());
        assert!(common.copied(text("a")).is_some());
    }
}
