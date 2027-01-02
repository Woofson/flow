//! Copied texts between a host and a client, over a bad network.

use std::{
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, OnceLock,
        mpsc::{Receiver, RecvTimeoutError, channel},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    clipboard::Sharing,
    connection::{Host, Offer, connect},
    identity::Identity,
    input::{Hands, send},
    link::{NetworkEnd, Others},
    live::{Ended, Live},
    rights::Rights,
    view::{Wishes, view},
};
use flow_proto::{
    clipboard::{Copied, MAX_COPY},
    control::{Capability, Mode},
    input::Input,
    link::{HEADER_LEN, MAX_TO_SCREEN, ToNetwork, ToScreen, header},
};
use tokio::task::{self, JoinHandle};

mod network;

use network::bad_network;

const SOON: Duration = Duration::from_secs(10);
/// Long enough for something that should not come, over this network.
const QUIET: Duration = Duration::from_millis(300);
const MODE: Mode = Mode {
    width: 1920,
    height: 1080,
    refresh_hz: 60,
};

fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

fn copied(text: &str) -> Copied {
    Copied::new(text.into()).unwrap()
}

/// The part of the host that has the screen, as two pipes.
struct Part {
    output: io::PipeWriter,
    heard: Receiver<ToScreen>,
}

impl Part {
    fn new() -> (io::PipeReader, io::PipeWriter, Self) {
        let (mut from_network, to_screen) = io::pipe().unwrap();
        let (from_screen, output) = io::pipe().unwrap();
        let (send, heard) = channel();
        thread::spawn(move || {
            let mut head = [0; HEADER_LEN];
            while from_network.read_exact(&mut head).is_ok() {
                let (kind, len) = header(head, MAX_TO_SCREEN).unwrap();
                let mut body = vec![0; len];
                from_network.read_exact(&mut body).unwrap();
                if send.send(ToScreen::parse(kind, &body).unwrap()).is_err() {
                    return;
                }
            }
        });
        (from_screen, to_screen, Self { output, heard })
    }

    fn say(&mut self, message: &ToNetwork) {
        self.output.write_all(&message.to_bytes().unwrap()).unwrap();
    }

    fn copies(&mut self, text: &str) {
        self.say(&ToNetwork::Copied(copied(text)));
    }

    /// Whether it may have the clipboard.
    fn starts(&self) -> bool {
        loop {
            if let ToScreen::Start(start) = self.heard.recv_timeout(SOON).unwrap() {
                return start.clipboard;
            }
        }
    }

    /// The next text that comes within this time.
    fn paste(&self, limit: Duration) -> Option<String> {
        let start = Instant::now();
        loop {
            let left = limit.saturating_sub(start.elapsed());
            match self.heard.recv_timeout(left) {
                Ok(ToScreen::Paste(text)) => return Some(text.as_str().into()),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => panic!("it is gone"),
            }
        }
    }
}

/// A session with a client that has everything.
struct Session {
    part: Part,
    others: Others,
    sharing: Arc<Sharing>,
    /// What the host has copied.
    came: Receiver<Copied>,
    hands: Hands,
    relay: JoinHandle<Ended>,
}

impl Session {
    async fn begin(rights: Rights, rate: f64) -> Self {
        let (host_id, client_id) = [(); 2].map(|()| Identity::generate().unwrap().0).into();
        let can = [Capability::HEVC, Capability::INPUT, Capability::CLIPBOARD];
        let offer = Offer::new(can.to_vec());
        let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let theirs = rights.limit(&offer);
        let host = Host::listen(local, host_id.clone(), theirs, |_| true).unwrap();
        let network = bad_network(host.address().unwrap(), rate).await;
        let (at_host, at_client) = tokio::join!(
            async { host.next().await.unwrap().finish().await },
            connect(network.address, host_id.fingerprint(), &client_id, &offer)
        );
        let at_client = at_client.unwrap();
        let (hands, outbox) = Hands::new();
        tokio::spawn(send(at_client.datagrams.clone(), outbox));
        let sharing = Arc::new(Sharing::new(true));
        sharing.focus(true).unwrap();
        let (news, came) = channel();
        tokio::spawn({
            // Whatever the host offers: this one may be a client that does not care.
            let (sharing, datagrams) = (sharing.clone(), at_client.datagrams.clone());
            async move {
                let arrived = |copied| drop(news.send(copied));
                sharing.run(&datagrams, arrived).await
            }
        });
        tokio::spawn(async move {
            let _host = host;
            view(at_client, MODE, now, &Wishes::default(), |_| {}).await
        });
        let (input, output, part) = Part::new();
        let end = NetworkEnd::changing();
        let others = end.others();
        others.first(input, output).unwrap();
        let live = Live::begin(at_host.unwrap(), 20_000_000, now, end.nudge());
        let live = live.await.unwrap();
        let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
        Self {
            part,
            others,
            sharing,
            came,
            hands,
            relay,
        }
    }

    fn client_copies(&self, text: &str) {
        self.sharing.copied(Some(copied(text))).unwrap();
    }

    fn came(&self) -> Copied {
        self.came.recv_timeout(SOON).unwrap()
    }

    fn nothing_came(&self) {
        let came = self.came.recv_timeout(QUIET);
        assert_eq!(came, Err(RecvTimeoutError::Timeout));
    }

    async fn end(mut self) {
        self.part.say(&ToNetwork::End("enough".into()));
        let ended = self.relay.await.unwrap();
        assert!(
            matches!(&ended, Ended::Here(why) if why == "enough"),
            "{ended:?}"
        );
    }
}

/// Everything that often goes wrong.
const HARD: &str = "Bølgen\nblå 🐊 漢字\r\n\n\ttab, \"quotes\" and a space at the end \n";

#[tokio::test(flavor = "multi_thread")]
async fn texts_arrive_unchanged_in_both_directions() {
    let mut session = Session::begin(Rights::ALL, 12.5e6).await;
    let session = task::spawn_blocking(move || {
        assert!(session.part.starts());
        session.client_copies(HARD);
        assert_eq!(session.part.paste(SOON).as_deref(), Some(HARD));
        session.part.copies(HARD);
        assert_eq!(session.came(), copied(HARD));
        session.part.say(&ToNetwork::Copied(Copied::TooLong));
        assert_eq!(session.came(), Copied::TooLong);

        // Both at once, as long as they can be.
        let long = |letter: &str| letter.repeat(MAX_COPY / letter.len());
        let (ours, theirs) = (long("🐊"), long("line\n"));
        session.client_copies(&ours);
        session.part.copies(&theirs);
        // A key does not wait for them.
        let pressed = Instant::now();
        session.hands.key(30, true);
        loop {
            match session.part.heard.recv_timeout(SOON).unwrap() {
                ToScreen::Input(Input::Key { code: 30, .. }) => break,
                ToScreen::Paste(_) => panic!("the key came after the text"),
                _ => {}
            }
        }
        println!("the key took {:?}", pressed.elapsed());
        assert!(session.part.paste(SOON).unwrap() == ours);
        assert!(session.came() == copied(&theirs));
        println!("both texts took {:?}", pressed.elapsed());
        session
    });
    session.await.unwrap().end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_without_the_right_gets_nothing_and_sets_nothing() {
    let rights = Rights {
        clipboard: false,
        ..Rights::ALL
    };
    let mut session = Session::begin(rights, 12.5e6).await;
    let session = task::spawn_blocking(move || {
        assert!(!session.part.starts());
        session.client_copies("for the host");
        // That part should not even say it.
        session.part.copies("from the host");
        assert_eq!(session.part.paste(QUIET), None);
        session.nothing_came();
        // The rest goes on.
        session.hands.key(30, true);
        let key = |m: &ToScreen| matches!(m, ToScreen::Input(Input::Key { .. }));
        while !key(&session.part.heard.recv_timeout(SOON).unwrap()) {}
        session
    });
    session.await.unwrap().end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_can_switch_it_off_and_on() {
    let mut session = Session::begin(Rights::ALL, 12.5e6).await;
    let session = task::spawn_blocking(move || {
        assert!(session.part.starts());
        // The host sends nothing before it has heard that the client wants it. It hears that
        // before this text.
        session.client_copies("ready");
        assert_eq!(session.part.paste(SOON).as_deref(), Some("ready"));
        session.part.copies("first");
        assert_eq!(session.came(), copied("first"));
        session.sharing.switch(false);
        thread::sleep(QUIET);
        session.part.copies("never leaves the host");
        session.client_copies("never leaves the client");
        session.nothing_came();
        session.sharing.switch(true);
        session.nothing_came();
        assert_eq!(session.part.paste(QUIET), None);
        session.part.copies("never leaves the host");
        assert_eq!(session.came(), copied("never leaves the host"));
        session
    });
    session.await.unwrap().end().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_passes_while_windows_asks_for_something() {
    let mut session = Session::begin(Rights::ALL, 12.5e6).await;
    let session = task::spawn_blocking(move || {
        assert!(session.part.starts());
        let (input, output, other) = Part::new();
        session.others.add(input, output).unwrap();
        // That part has the desktop with the prompt.
        assert!(!other.starts());
        session.client_copies("during the prompt");
        session.part.copies("a password");
        assert_eq!(other.paste(QUIET), None);
        assert_eq!(session.part.paste(QUIET), None);
        session.nothing_came();
        drop(other);
        // The client has copied this for the host, so it is there afterwards. What was copied on
        // the host meanwhile is never sent.
        let pasted = session.part.paste(SOON);
        assert_eq!(pasted.as_deref(), Some("during the prompt"));
        session.nothing_came();

        // Somebody signs in, and the user still wants to paste it.
        let (input, output, second) = Part::new();
        session.others.first(input, output).unwrap();
        assert!(second.starts());
        let pasted = second.paste(SOON);
        assert_eq!(pasted.as_deref(), Some("during the prompt"));
        session.part = second;
        // Not once something newer was copied there.
        session.part.copies("newer");
        assert_eq!(session.came(), copied("newer"));
        let (input, output, third) = Part::new();
        session.others.first(input, output).unwrap();
        assert!(third.starts());
        assert_eq!(third.paste(QUIET), None);
        session.part = third;
        session
    });
    session.await.unwrap().end().await;
}
