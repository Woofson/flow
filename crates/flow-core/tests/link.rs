//! The two parts of a host when one of them dies, hangs or talks nonsense.

use std::{
    convert::Infallible,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::TryRecvError,
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Error, Host, Offer, Session, connect},
    display::DisplayMode,
    identity::Identity,
    input::{Controls, Hands, send},
    link::{NetworkEnd, ScreenEnd},
    live::{Ended, Live, NOBODY},
    rights::Rights,
    view::{Event, Wishes, view},
};
use flow_proto::{
    control::{Capability, Cover, Message, Mode, Special},
    input::{Button, Input},
    link::{Frame, HEADER_LEN, MAX_TO_SCREEN, Start, State, ToNetwork, ToScreen, header},
};
use tokio::{
    task::{self, JoinHandle},
    time::sleep,
};

mod parts;

use parts::linked;

const SOON: Duration = Duration::from_secs(5);
const MODE: Mode = Mode {
    width: 1920,
    height: 1080,
    refresh_hz: 60,
};

fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

#[derive(Clone, Default)]
struct Keys(Arc<Mutex<Vec<(u16, bool)>>>);

impl Keys {
    fn seen(&self) -> Vec<(u16, bool)> {
        self.0.lock().unwrap().clone()
    }
}

impl Controls for Keys {
    type Error = Infallible;
    fn key(&mut self, code: u16, down: bool) -> Result<(), Infallible> {
        self.0.lock().unwrap().push((code, down));
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<(), Infallible> {
        Ok(())
    }
    fn wheel(&mut self, _: i16, _: i16) -> Result<(), Infallible> {
        Ok(())
    }
    fn move_to(&mut self, _: u16, _: u16) -> Result<(), Infallible> {
        Ok(())
    }
    fn move_by(&mut self, _: f64, _: f64) -> Result<(), Infallible> {
        Ok(())
    }
}

/// A host with a client that watches until the end, and that client's hands.
async fn client(
    host: &Host,
    address: SocketAddr,
    id: &Identity,
) -> (Session, JoinHandle<Error>, Hands) {
    client_that_sees(host, address, id, Seen::default()).await
}

async fn client_that_sees(
    host: &Host,
    address: SocketAddr,
    id: &Identity,
    seen: Seen,
) -> (Session, JoinHandle<Error>, Hands) {
    client_with_wishes(host, address, id, seen, Arc::default()).await
}

async fn client_with_wishes(
    host: &Host,
    address: SocketAddr,
    id: &Identity,
    seen: Seen,
    wishes: Arc<Wishes>,
) -> (Session, JoinHandle<Error>, Hands) {
    let host_id = host_key().fingerprint();
    let offer = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
    let (at_host, at_client) = tokio::join!(
        async { host.next().await.unwrap().finish().await },
        connect(address, host_id, id, &offer)
    );
    let at_client = at_client.unwrap();
    let (hands, outbox) = Hands::new();
    tokio::spawn(send(at_client.datagrams.clone(), outbox));
    let viewing =
        tokio::spawn(async move { view(at_client, MODE, now, &wishes, |e| seen.add(&e)).await });
    (at_host.unwrap(), viewing, hands)
}

fn host_key() -> Identity {
    static KEY: OnceLock<Identity> = OnceLock::new();
    KEY.get_or_init(|| Identity::generate().unwrap().0).clone()
}

fn host() -> (Host, SocketAddr) {
    host_that_can(&[])
}

fn host_that_can(more: &[Capability]) -> (Host, SocketAddr) {
    let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let offer = Offer::new([&[Capability::HEVC, Capability::INPUT], more].concat());
    let host = Host::listen(local, host_key(), offer, |_| true).unwrap();
    let address = host.address().unwrap();
    (host, address)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_hears_that_the_part_with_the_screen_died() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let (session, viewing, _hands) = client(&host, address, &id).await;
    let (network_end, screen_end) = linked(now);
    let live = Live::begin(session, 1_000_000, now, network_end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&network_end, "").map(|_| ()));
    let show = screen_end.next(SOON).unwrap().unwrap();
    // Closes the pipe, like the end of the program does.
    drop(screen_end);
    assert!(relay.await.unwrap().is_err());
    assert!(matches!(viewing.await.unwrap(), Error::Refused(why) if why.contains("stopped")));
    drop(show);
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_of_one_client_reaches_the_next() {
    let (host, address) = host();
    let (network_end, screen_end) = linked(now);
    let mut network_end = Some(network_end);
    for round in 0..20_u16 {
        let id = Identity::generate().unwrap().0;
        let (session, viewing, hands) = client(&host, address, &id).await;
        let end = network_end.take().unwrap();
        let live = Live::begin(session, 1_000_000, now, end.nudge());
        let live = live.await.unwrap();
        let relay = task::spawn_blocking(move || {
            let (ended, _) = live.relay(&end, "").unwrap();
            (ended, end)
        });
        let mut show = screen_end.next(SOON).unwrap().unwrap();
        let (inputs, keys) = (show.take_inputs().unwrap(), Keys::default());
        let desk = thread::spawn({
            let mut keys = keys.clone();
            move || inputs.run(&mut keys, &AtomicBool::new(false)).unwrap()
        });
        let key = 30 + round;
        hands.key(key, true);
        let start = Instant::now();
        while keys.seen().is_empty() && start.elapsed() < SOON {
            sleep(Duration::from_millis(1)).await;
        }
        // Still on the way when the session ends.
        for _ in 0..100 {
            hands.key(100, true);
            hands.key(100, false);
        }
        if round % 2 == 0 {
            viewing.abort();
            let _ = viewing.await;
            drop(hands);
            let start = Instant::now();
            while show.end_reason().is_none() && start.elapsed() < SOON {
                sleep(Duration::from_millis(1)).await;
            }
        }
        show.end("enough");
        let (ended, end) = relay.await.unwrap();
        network_end = Some(end);
        assert_eq!(matches!(ended, Ended::Gone(_)), round % 2 == 0, "{ended:?}");
        // The next one takes the place of this one, which ends the inputs at the latest.
        let seen = keys.seen();
        assert_eq!(seen[0], (key, true), "round {round}");
        assert!(seen.iter().all(|(code, _)| [key, 100].contains(code)));
        drop(desk);
    }
}

/// What a client gets to see.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl Seen {
    fn add(&self, event: &Event<'_>) {
        let text = match event {
            Event::Frame { frame, .. } => {
                let key = if frame.info.keyframe { " key" } else { "" };
                format!("{}{key}", String::from_utf8_lossy(&frame.data))
            }
            Event::Pointer(pointer) => format!("pointer {}", pointer.is_some()),
            Event::Held(held) => format!("held {held}"),
            Event::Covered(cover) => format!("cover {cover:?}"),
            Event::Started { mode, .. } => {
                format!("size {}x{}@{}", mode.width, mode.height, mode.refresh_hz)
            }
            _ => return,
        };
        self.0.lock().unwrap().push(text);
    }

    /// Waits for both, in any order, and forgets everything.
    fn wait_for_both(&self, wanted: [&str; 2]) {
        let start = Instant::now();
        loop {
            let mut seen = self.0.lock().unwrap();
            if wanted
                .iter()
                .all(|wanted| seen.iter().any(|text| text == wanted))
            {
                return seen.clear();
            }
            assert!(start.elapsed() < SOON, "not {wanted:?}, but {seen:?}");
            drop(seen);
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Waits for it, and forgets everything up to it.
    fn wait_for(&self, wanted: &str) {
        let start = Instant::now();
        loop {
            let mut seen = self.0.lock().unwrap();
            if let Some(at) = seen.iter().position(|text| text == wanted) {
                seen.drain(..=at);
                return;
            }
            assert!(start.elapsed() < SOON, "no {wanted:?}, but {seen:?}");
            drop(seen);
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// One of the parts that can have the screen, as two pipes.
struct Part {
    output: io::PipeWriter,
    heard: std::sync::mpsc::Receiver<ToScreen>,
}

impl Part {
    fn new(output: io::PipeWriter, mut input: io::PipeReader) -> Self {
        let (send, heard) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let mut head = [0; HEADER_LEN];
            while input.read_exact(&mut head).is_ok() {
                let (kind, len) = header(head, MAX_TO_SCREEN).unwrap();
                let mut body = vec![0; len];
                input.read_exact(&mut body).unwrap();
                if send.send(ToScreen::parse(kind, &body).unwrap()).is_err() {
                    return;
                }
            }
        });
        Self { output, heard }
    }

    fn say(&mut self, message: &ToNetwork) {
        self.output.write_all(&message.to_bytes().unwrap()).unwrap();
    }

    fn frame(&mut self, data: &str, key: bool) {
        let frame = Frame {
            key,
            ..Default::default()
        };
        self.say(&ToNetwork::Frame(frame, data.into()));
    }

    fn wait_for(&self, what: impl Fn(&ToScreen) -> bool) -> ToScreen {
        let start = Instant::now();
        while let Some(left) = SOON.checked_sub(start.elapsed()) {
            match self.heard.recv_timeout(left) {
                Ok(message) if what(&message) => return message,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        panic!("it did not come");
    }

    /// Waits until its pipes are closed.
    fn wait_for_end(&self) {
        let start = Instant::now();
        while !matches!(self.heard.try_recv(), Err(TryRecvError::Disconnected)) {
            assert!(start.elapsed() < SOON);
        }
    }
}

/// The ends for the network part, and the part with the screen.
fn part() -> (io::PipeReader, io::PipeWriter, Part) {
    let (from_network, to_screen) = io::pipe().unwrap();
    let (from_screen, to_network) = io::pipe().unwrap();
    (from_screen, to_screen, Part::new(to_network, from_network))
}

fn is_key(message: &ToScreen, code: u16) -> bool {
    matches!(message, ToScreen::Input(Input::Key { code: c, down: true }) if *c == code)
}

#[tokio::test(flavor = "multi_thread")]
async fn another_part_can_have_the_screen_for_a_while() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let host_id = host_key().fingerprint();
    let offer = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
    let (at_host, at_client) = tokio::join!(
        async { host.next().await.unwrap().finish().await },
        connect(address, host_id, &id, &offer)
    );
    let (session, at_client) = (at_host.unwrap(), at_client.unwrap());
    let (hands, outbox) = Hands::new();
    tokio::spawn(send(at_client.datagrams.clone(), outbox));
    let seen = Seen::default();
    let viewing = tokio::spawn({
        let seen = seen.clone();
        async move { view(at_client, MODE, now, &Wishes::default(), |e| seen.add(&e)).await }
    });

    let (input, output, mut first) = part();
    let end = NetworkEnd::new(input, output).unwrap();
    let others = end.others();

    // Nobody is connected, so there is nothing to have.
    let (input, output, early) = part();
    others.add(input, output).unwrap();
    let start = Instant::now();
    while !matches!(early.heard.try_recv(), Err(TryRecvError::Disconnected)) {
        assert!(!end.is_closed() && start.elapsed() < SOON);
    }
    drop(early);

    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
    let steps = task::spawn_blocking(move || {
        let started = first.wait_for(|m| matches!(m, ToScreen::Start(_)));
        first.frame("first", true);
        // Pictures and other news overtake each other on their way.
        seen.wait_for("first key");
        first.say(&ToNetwork::Held(true));
        first.say(&ToNetwork::Look(None));
        seen.wait_for("held true");
        hands.key(30, true);
        first.wait_for(|m| is_key(m, 30));

        // Once it leaves by itself, once it dies, and once in the middle of a message.
        for round in 0..3 {
            let (input, output, mut other) = part();
            others.add(input, output).unwrap();
            let start = other.wait_for(|m| matches!(m, ToScreen::Start(_)));
            let (ToScreen::Start(start), ToScreen::Start(wanted)) = (start, &started) else {
                unreachable!();
            };
            assert_eq!((start.mode, start.input), (wanted.mode, true));
            seen.wait_for("held false");
            // The first part holds nothing any more, and makes no pictures.
            first.wait_for(|m| matches!(m, ToScreen::Input(Input::ReleaseAll)));
            first.wait_for(|m| matches!(m, ToScreen::State(state) if state.busy));
            first.frame("late", true);
            first.say(&ToNetwork::Held(false));
            first.say(&ToNetwork::Held(true));
            other.frame("other", true);
            seen.wait_for("other key");
            // A password does not get to the first part.
            hands.key(31, true);
            hands.key(31, false);
            other.wait_for(|m| is_key(m, 31));
            other.frame("second", false);
            seen.wait_for("second");
            match round {
                0 => other.say(&ToNetwork::End("done".into())),
                1 => {}
                _ => other.output.write_all(&[1, 0, 0]).unwrap(),
            }
            if round == 0 {
                other.wait_for_end();
            }
            drop(other);

            // The client can do nothing with this one.
            first.frame("broken", false);
            first.wait_for(|m| matches!(m, ToScreen::State(s) if !s.busy && s.key));
            first.frame("back", true);
            seen.wait_for("back key");
            hands.key(32, true);
            hands.key(32, false);
            let next = first.wait_for(|m| matches!(m, ToScreen::Input(Input::Key { .. })));
            assert!(is_key(&next, 32), "{next:?}");
            assert!(!seen.0.lock().unwrap().iter().any(|t| t == "broken"));
        }

        // One takes the place of another, and the session ends while it is there.
        let (input, output, old) = part();
        others.add(input, output).unwrap();
        old.wait_for(|m| matches!(m, ToScreen::Start(_)));
        let (input, output, mut new) = part();
        others.add(input, output).unwrap();
        old.wait_for_end();
        new.frame("new", true);
        seen.wait_for("new key");
        first.say(&ToNetwork::End("enough".into()));
        new.wait_for_end();
        first
    });
    let _first = steps.await.unwrap();
    assert!(matches!(relay.await.unwrap(), Ended::Here(why) if why == "enough"));
    let why = viewing.await.unwrap();
    assert!(
        matches!(&why, Error::Refused(why) if why == "enough"),
        "{why:?}"
    );
}

/// Somebody signs in and out again, and the client sees all of it in one session.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_stays_while_the_first_part_changes() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let host_id = host_key().fingerprint();
    let offer = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
    let (at_host, at_client) = tokio::join!(
        async { host.next().await.unwrap().finish().await },
        connect(address, host_id, &id, &offer)
    );
    let (session, at_client) = (at_host.unwrap(), at_client.unwrap());
    let (hands, outbox) = Hands::new();
    tokio::spawn(send(at_client.datagrams.clone(), outbox));
    let seen = Seen::default();
    let viewing = tokio::spawn({
        let seen = seen.clone();
        async move { view(at_client, MODE, now, &Wishes::default(), |e| seen.add(&e)).await }
    });

    let end = NetworkEnd::changing();
    end.ready().unwrap();
    let others = end.others();
    // One that is gone before there is a client does no harm.
    let (input, output, gone) = part();
    others.first(input, output).unwrap();
    let start = Instant::now();
    while !matches!(gone.heard.try_recv(), Ok(ToScreen::Ready)) {
        assert!(!end.is_closed() && start.elapsed() < SOON);
    }
    drop(gone);
    thread::sleep(Duration::from_millis(50));
    assert!(!end.is_closed());

    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "me").map(|_| ()));
    let steps = task::spawn_blocking(move || {
        for round in 0..3 {
            let (input, output, mut first) = part();
            others.first(input, output).unwrap();
            first.wait_for(|m| matches!(m, ToScreen::Ready));
            let start = first.wait_for(|m| matches!(m, ToScreen::Start(_)));
            assert!(matches!(start, ToScreen::Start(s) if s.mode == MODE && s.input));
            // The client knows nothing of what came before.
            first.wait_for(|m| matches!(m, ToScreen::State(state) if state.key));
            first.frame("broken", false);
            first.frame("fresh", true);
            seen.wait_for("fresh key");
            assert!(!seen.0.lock().unwrap().iter().any(|t| t == "broken"));

            // The sign-in screen, for example.
            let (input, output, mut other) = part();
            others.add(input, output).unwrap();
            other.wait_for(|m| matches!(m, ToScreen::Start(_)));
            // So that what it hears later is not from before.
            first.wait_for(|m| matches!(m, ToScreen::State(state) if state.busy));
            other.frame("other", true);
            seen.wait_for("other key");
            hands.key(31, true);
            other.wait_for(|m| is_key(m, 31));
            match round {
                // The first part leaves before the other one,
                0 => {
                    drop(first);
                    other.frame("later", false);
                    seen.wait_for("later");
                    drop(other);
                }
                // or after it,
                1 => {
                    drop(other);
                    first.wait_for(|m| matches!(m, ToScreen::State(s) if !s.busy && s.key));
                    first.frame("back", true);
                    seen.wait_for("back key");
                    hands.key(32, true);
                    first.wait_for(|m| is_key(m, 32));
                    drop(first);
                    // What is typed now reaches nobody.
                    hands.key(33, true);
                }
                // or only when the next one is there. What it says then does not count.
                _ => {
                    let (input, output, new) = part();
                    others.first(input, output).unwrap();
                    new.wait_for(|m| matches!(m, ToScreen::Start(_)));
                    let end = ToNetwork::End("old".into()).to_bytes().unwrap();
                    let _ = first.output.write_all(&end);
                    first.wait_for_end();
                    drop(other);
                    new.wait_for(|m| matches!(m, ToScreen::State(s) if !s.busy && s.key));
                    return (new, others.stop());
                }
            }
        }
        unreachable!()
    });
    let _new = steps.await.unwrap();
    assert!(relay.await.unwrap().is_err());
    let why = viewing.await.unwrap();
    assert!(
        matches!(&why, Error::Refused(why) if why == "the host has stopped"),
        "{why}"
    );
}

/// Nobody may sign in through this host.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_hears_that_nobody_is_signed_in_any_more() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let (session, viewing, _hands) = client(&host, address, &id).await;
    let end = NetworkEnd::changing();
    let (others, nobody) = (end.others(), end.nobody());
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || {
        let ended = live.relay(&end, "").map(|(ended, _)| ended);
        (ended, end.is_closed())
    });
    others.nobody();
    let (ended, closed) = relay.await.unwrap();
    assert!(matches!(ended, Ok(Ended::Here(why)) if why == NOBODY) && !closed);
    assert!(matches!(viewing.await.unwrap(), Error::Refused(why) if why == NOBODY));
    let is_nobody = || nobody.load(std::sync::atomic::Ordering::Relaxed);
    assert!(is_nobody());
    let (input, output, _part) = part();
    others.first(input, output).unwrap();
    assert!(!is_nobody());
}

/// A host that was not installed shows the screen that is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_sees_the_size_and_what_covers_the_screen() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let seen = Seen::default();
    let (session, viewing, _hands) = client_that_sees(&host, address, &id, seen.clone()).await;
    let (input, output, mut part) = part();
    let end = NetworkEnd::new(input, output).unwrap();
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "").map(|(ended, _)| ended));
    task::spawn_blocking(move || {
        part.wait_for(|message| matches!(message, ToScreen::Start(_)));
        let size = |width, height| {
            ToNetwork::Showing(Mode {
                width,
                height,
                refresh_hz: 75,
            })
        };
        for round in 0..20 {
            for (width, height) in [(1920, 1200), (1280, 720)] {
                part.say(&size(width, height));
                // Sizes that cannot be change nothing.
                part.say(&size(0, 1));
                let name = format!("{round} {width}");
                part.frame(&name, true);
                part.frame(&format!("{name} more"), false);
                // They come in different ways, so either can be the first.
                let size = format!("size {width}x{height}@75");
                seen.wait_for_both([&size, &format!("{name} more")]);
            }
            part.say(&ToNetwork::Covered(Some(Cover::Locked)));
            seen.wait_for("cover Some(Locked)");
            part.say(&ToNetwork::Covered(None));
            seen.wait_for("cover None");
        }
        part.say(&ToNetwork::End("enough".into()));
    })
    .await
    .unwrap();
    assert!(matches!(relay.await.unwrap(), Ok(Ended::Here(why)) if why == "enough"));
    assert!(matches!(viewing.await.unwrap(), Error::Refused(why) if why == "enough"));
}

fn size(width: u16, height: u16) -> Mode {
    Mode {
        width,
        height,
        ..MODE
    }
}

/// Waits for the next size that the part with the screen hears of.
fn next_size(part: &Part) -> Mode {
    match part.wait_for(|m| matches!(m, ToScreen::Resize(_))) {
        ToScreen::Resize(mode) => mode,
        _ => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_gets_another_size_during_the_session() {
    let (host, address) = host_that_can(&[Capability::RESIZE]);
    let id = Identity::generate().unwrap().0;
    let (seen, wishes) = (Seen::default(), Arc::new(Wishes::default()));
    let connected = client_with_wishes(&host, address, &id, seen.clone(), wishes.clone());
    let (session, _viewing, hands) = connected.await;
    let end = NetworkEnd::changing();
    let others = end.others();
    let (input, output, mut first) = part();
    others.first(input, output).unwrap();
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
    let steps = task::spawn_blocking(move || {
        first.wait_for(|m| matches!(m, ToScreen::Start(_)));
        first.frame("old", true);
        seen.wait_for("old key");

        // Impossible sizes go nowhere, and the session goes on.
        for (width, height) in [(0, 0), (1281, 720), (u16::MAX, u16::MAX)] {
            wishes.resize(size(width, height));
            thread::sleep(Duration::from_millis(20));
        }
        wishes.resize(size(1280, 720));
        assert_eq!(next_size(&first), size(1280, 720));
        first.say(&ToNetwork::Showing(size(1280, 720)));
        first.frame("new", true);
        seen.wait_for_both(["size 1280x720@60", "new key"]);
        hands.key(30, true);
        first.wait_for(|m| is_key(m, 30));

        // However many come, the last one arrives.
        for step in 0..500 {
            wishes.resize(size(1000 + 2 * step, 800));
        }
        let mut sizes = 1;
        while next_size(&first) != size(1998, 800) {
            sizes += 1;
        }
        assert!(sizes <= 500);

        // This host only has a similar size, and so does whoever takes the screen.
        first.say(&ToNetwork::Showing(size(1920, 800)));
        seen.wait_for("size 1920x800@60");
        let (input, output, mut other) = part();
        others.add(input, output).unwrap();
        let start = other.wait_for(|m| matches!(m, ToScreen::Start(_)));
        assert!(matches!(start, ToScreen::Start(s) if s.mode == size(1920, 800)));
        // Another size has to wait until that one is gone.
        wishes.resize(size(1998, 802));
        thread::sleep(Duration::from_millis(100));
        while let Ok(message) = first.heard.try_recv() {
            assert!(!matches!(message, ToScreen::Resize(_)));
        }
        other.say(&ToNetwork::End(String::new()));
        other.wait_for_end();
        assert_eq!(next_size(&first), size(1998, 802));

        // A new first part begins with the size that the client wants.
        let (input, output, mut second) = part();
        others.first(input, output).unwrap();
        let start = second.wait_for(|m| matches!(m, ToScreen::Start(_)));
        assert!(matches!(start, ToScreen::Start(s) if s.mode == size(1998, 802)));
        seen.wait_for("size 1998x802@60");
        second.say(&ToNetwork::End("enough".into()));
        hands
    });
    // Without them, the client would end the session at the same time.
    let _hands = steps.await.unwrap();
    let ended = relay.await.unwrap();
    assert!(
        matches!(&ended, Ended::Here(why) if why == "enough"),
        "{ended:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_cannot_change_the_size_is_not_asked() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let wishes = Arc::new(Wishes::default());
    let connected = client_with_wishes(&host, address, &id, Seen::default(), wishes.clone());
    let (session, _viewing, hands) = connected.await;
    let (input, output, mut first) = part();
    let end = NetworkEnd::new(input, output).unwrap();
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
    let steps = task::spawn_blocking(move || {
        first.wait_for(|m| matches!(m, ToScreen::Start(_)));
        wishes.resize(size(1280, 720));
        thread::sleep(Duration::from_millis(200));
        hands.key(30, true);
        let next = first.wait_for(|m| matches!(m, ToScreen::Resize(_)) || is_key(m, 30));
        assert!(is_key(&next, 30));
        first.say(&ToNetwork::End("enough".into()));
    });
    steps.await.unwrap();
    relay.await.unwrap();
}

const BOTH: [Capability; 2] = [Capability::LOCK, Capability::CTRL_ALT_DEL];

#[tokio::test(flavor = "multi_thread")]
async fn a_client_can_ask_for_what_the_host_offers() {
    // The host cannot do the second one.
    let (host, address) = host_that_can(&[Capability::LOCK]);
    let id = Identity::generate().unwrap().0;
    let wishes = Arc::new(Wishes::default());
    let connected = client_with_wishes(&host, address, &id, Seen::default(), wishes.clone());
    let (session, _viewing, hands) = connected.await;
    let end = NetworkEnd::changing();
    let others = end.others();
    let (input, output, mut first) = part();
    others.first(input, output).unwrap();
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
    let steps = task::spawn_blocking(move || {
        first.wait_for(|m| matches!(m, ToScreen::Start(_)));
        let special = |part: &Part| match part.wait_for(|m| matches!(m, ToScreen::Special(_))) {
            ToScreen::Special(special) => special,
            _ => unreachable!(),
        };
        wishes.special(Special::CtrlAltDel);
        wishes.special(Special::Lock);
        assert_eq!(special(&first), Special::Lock);
        // Again, and also while another part has the screen.
        let (input, output, other) = part();
        others.add(input, output).unwrap();
        other.wait_for(|m| matches!(m, ToScreen::Start(_)));
        wishes.special(Special::Lock);
        assert_eq!(special(&first), Special::Lock);
        hands.key(30, true);
        let next = other.wait_for(|m| matches!(m, ToScreen::Special(_)) || is_key(m, 30));
        assert!(is_key(&next, 30));
        first.say(&ToNetwork::End("enough".into()));
    });
    steps.await.unwrap();
    relay.await.unwrap();
}

/// The client asks although nobody has offered it anything.
#[tokio::test(flavor = "multi_thread")]
async fn who_may_only_watch_cannot_ask_for_anything() {
    let input = Capability::INPUT;
    for (at_host, at_client) in [
        (vec![Capability::HEVC, BOTH[0], BOTH[1]], vec![input]),
        (vec![Capability::HEVC, BOTH[0], BOTH[1], input], vec![]),
        (vec![Capability::HEVC, input], vec![input]),
    ] {
        let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let host = Host::listen(local, host_key(), Offer::new(at_host), |_| true).unwrap();
        let address = host.address().unwrap();
        let id = Identity::generate().unwrap().0;
        let offer = Offer::new([vec![Capability::HEVC], at_client].concat());
        let (key, next) = (host_key().fingerprint(), async {
            host.next().await.unwrap().finish().await
        });
        let (session, client) = tokio::join!(next, connect(address, key, &id, &offer));
        let mut client = client.unwrap();
        client
            .sender
            .send(&Message::Start { mode: MODE })
            .await
            .unwrap();
        let (input, output, mut first) = part();
        let end = NetworkEnd::new(input, output).unwrap();
        let live = Live::begin(session.unwrap(), 1_000_000, now, end.nudge());
        let live = live.await.unwrap();
        let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
        for message in [
            Message::Special(Special::Lock),
            Message::Special(Special::CtrlAltDel),
            // To see that the others were read.
            Message::Resize {
                mode: size(1280, 720),
            },
        ] {
            client.sender.send(&message).await.unwrap();
        }
        let steps = task::spawn_blocking(move || {
            let asks = |m: &ToScreen| matches!(m, ToScreen::Special(_) | ToScreen::Resize(_));
            let next = first.wait_for(asks);
            assert_eq!(next, ToScreen::Resize(size(1280, 720)));
            first.say(&ToNetwork::End("enough".into()));
        });
        steps.await.unwrap();
        relay.await.unwrap();
    }
}

#[test]
fn a_wish_counts_once_and_a_wrong_one_ends_the_link() {
    let (mut network, end, _other) = raw();
    network.write_all(&start()).unwrap();
    let show = end.next(SOON).unwrap().unwrap();
    assert_eq!(show.specials(), []);
    let mut special = ToScreen::Special(Special::Lock).to_bytes().unwrap();
    let all = [special.clone(), special.clone(), resize_to(800, 600)];
    network.write_all(&all.concat()).unwrap();
    let begin = Instant::now();
    while show.new_size().is_none() {
        assert!(begin.elapsed() < SOON);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(show.specials(), [Special::Lock]);
    assert_eq!(show.specials(), []);
    *special.last_mut().unwrap() = 99;
    network.write_all(&special).unwrap();
    assert!(end.next(SOON).is_err());
}

#[test]
fn asked_keys_come_after_the_typed_ones_and_end_with_the_client() {
    let (mut network, end, _other) = raw();
    network.write_all(&start()).unwrap();
    let mut show = end.next(SOON).unwrap().unwrap();
    let (inputs, mut keys) = (show.take_inputs().unwrap(), Keys::default());
    let typed = ToScreen::Input(Input::Key {
        code: 30,
        down: true,
    });
    network.write_all(&typed.to_bytes().unwrap()).unwrap();
    network.write_all(&resize_to(800, 600)).unwrap();
    let begin = Instant::now();
    while show.new_size().is_none() {
        assert!(begin.elapsed() < SOON);
        thread::sleep(Duration::from_millis(1));
    }
    show.press(&[29, 56, 111]);
    let gone = ToScreen::Gone("it left".into()).to_bytes().unwrap();
    network.write_all(&gone).unwrap();
    while show.end_reason().is_none() {
        assert!(begin.elapsed() < SOON);
        thread::sleep(Duration::from_millis(1));
    }
    show.press(&[31]);
    // Ends by itself, because nothing more can come.
    let Ok(()) = inputs.run(&mut keys, &AtomicBool::new(false));
    let pressed = [29, 56, 111].map(|code| (code, true));
    let released = [111, 56, 29].map(|code| (code, false));
    let all = [&[(30, true)][..], &pressed, &released, &[(30, false)]].concat();
    assert_eq!(keys.seen(), all);
}

fn resize_to(width: u16, height: u16) -> Vec<u8> {
    ToScreen::Resize(size(width, height)).to_bytes().unwrap()
}

#[test]
fn only_the_newest_size_counts_and_a_wrong_one_ends_the_link() {
    let (mut network, end, _other) = raw();
    network.write_all(&start()).unwrap();
    let show = end.next(SOON).unwrap().unwrap();
    assert_eq!(show.new_size(), None);
    let resize = |mode| ToScreen::Resize(mode).to_bytes().unwrap();
    let both = [resize(size(1280, 720)), resize(size(800, 600)), key(true)];
    network.write_all(&both.concat()).unwrap();
    let begin = Instant::now();
    let mut last = None;
    while last.is_none_or(|mode: DisplayMode| mode.width() != 800) {
        assert!(begin.elapsed() < SOON);
        last = show.new_size().or(last);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(show.new_size(), None);
    network.write_all(&resize(size(1, 1))).unwrap();
    assert!(end.next(SOON).is_err());
    assert!(show.end_reason().is_some());
}

/// It has connected just before that, and is served after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_is_late_hears_at_once_that_nobody_is_signed_in() {
    let (host, address) = host();
    let id = Identity::generate().unwrap().0;
    let (session, viewing, _hands) = client(&host, address, &id).await;
    let end = NetworkEnd::changing();
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    end.others().nobody();
    assert!(!end.is_closed());
    let relay = task::spawn_blocking(move || live.relay(&end, "").map(|(ended, _)| ended));
    let ended = tokio::time::timeout(Duration::from_secs(10), relay).await;
    let ended = ended.expect("it waits").unwrap();
    assert!(matches!(ended, Ok(Ended::Here(why)) if why == NOBODY));
    assert!(matches!(viewing.await.unwrap(), Error::Refused(why) if why == NOBODY));
}

/// The network part, as a pipe to write anything into.
fn raw() -> (impl Write, ScreenEnd, io::PipeReader) {
    let (from_network, to_screen) = io::pipe().unwrap();
    let (from_screen, to_network) = io::pipe().unwrap();
    let end = ScreenEnd::new(from_network, to_network, now).unwrap();
    (to_screen, end, from_screen)
}

fn start() -> Vec<u8> {
    let start = Start {
        mode: MODE,
        bits: 1_000_000,
        input: true,
        sound: false,
        clipboard: false,
        name: "a client".into(),
    };
    ToScreen::Start(start).to_bytes().unwrap()
}

fn key(down: bool) -> Vec<u8> {
    ToScreen::Input(Input::Key { code: 30, down })
        .to_bytes()
        .unwrap()
}

#[test]
fn the_reason_why_the_network_part_cannot_start_gets_through() {
    let (mut network, end, _other) = raw();
    let why = ToScreen::Failed("the address is in use".into());
    network.write_all(&why.to_bytes().unwrap()).unwrap();
    assert_eq!(end.ready(), Err("the address is in use".into()));

    let (network, end, _other) = raw();
    drop(network);
    assert!(end.ready().is_err());
}

#[test]
fn a_network_part_that_dies_holds_no_key() {
    let (mut network, end, _other) = raw();
    network.write_all(&[start(), key(true)].concat()).unwrap();
    let mut show = end.next(SOON).unwrap().unwrap();
    let (inputs, mut keys) = (show.take_inputs().unwrap(), Keys::default());
    let desk = thread::spawn({
        let mut keys = keys.clone();
        move || inputs.run(&mut keys, &AtomicBool::new(false)).unwrap()
    });
    while keys.seen().is_empty() {
        thread::sleep(Duration::from_millis(1));
    }
    drop(network);
    desk.join().unwrap();
    assert_eq!(keys.seen(), [(30, true), (30, false)]);
    assert!(show.end_reason().is_some());
    assert!(end.next(SOON).is_err());
    keys.key(0, false).unwrap();
}

/// A network part that says that the client was heard in the future.
#[test]
fn a_network_part_that_hangs_holds_no_key() {
    let (mut network, end, _other) = raw();
    let future = ToScreen::Heard(Duration::MAX / 2).to_bytes().unwrap();
    network
        .write_all(&[start(), future, key(true)].concat())
        .unwrap();
    let mut show = end.next(SOON).unwrap().unwrap();
    let (inputs, keys) = (show.take_inputs().unwrap(), Keys::default());
    let stop = Arc::new(AtomicBool::new(false));
    let desk = thread::spawn({
        let (mut keys, stop) = (keys.clone(), stop.clone());
        move || inputs.run(&mut keys, &stop).unwrap()
    });
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(keys.seen(), [(30, true), (30, false)]);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    desk.join().unwrap();
}

#[test]
fn the_encoder_gets_a_sensible_bitrate() {
    let (mut network, end, _other) = raw();
    network.write_all(&start()).unwrap();
    let show = end.next(SOON).unwrap().unwrap();
    assert_eq!(show.bits_per_second(), 1_000_000);
    for (bits, expected) in [(0, 100_000), (u32::MAX, 500_000_000)] {
        let state = State {
            taken: 0,
            bits,
            every: 0,
            key: false,
            busy: false,
        };
        let state = ToScreen::State(state).to_bytes().unwrap();
        network.write_all(&state).unwrap();
        let begin = Instant::now();
        while show.bits_per_second() != expected {
            assert!(begin.elapsed() < SOON);
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn too_much_input_ends_the_session() {
    let (mut network, end, _other) = raw();
    network.write_all(&start()).unwrap();
    // Nobody takes any of it.
    let show = end.next(SOON).unwrap().unwrap();
    for _ in 0..3000 {
        network.write_all(&key(true)).unwrap();
    }
    let begin = Instant::now();
    while show.end_reason().is_none() && begin.elapsed() < SOON {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(show.end_reason(), Some("too much input".into()));
}

#[test]
fn nonsense_ends_the_link_and_nothing_else() {
    let strange = [
        // A message of another kind, and one that is too long.
        vec![99, 0, 0, 0, 0],
        vec![1, 0xff, 0xff, 0xff, 0xff],
        b"remote-host: a line of text\n".to_vec(),
    ];
    for bytes in strange {
        let (mut network, end, _other) = raw();
        network.write_all(&bytes).unwrap();
        assert!(end.next(SOON).is_err(), "{bytes:?}");

        let (from_screen, mut screen) = io::pipe().unwrap();
        let end = NetworkEnd::new(from_screen, io::sink()).unwrap();
        let held = ToNetwork::Held(true).to_bytes().unwrap();
        screen.write_all(&[held, bytes].concat()).unwrap();
        let begin = Instant::now();
        while !end.is_closed() {
            assert!(begin.elapsed() < SOON);
            thread::sleep(Duration::from_millis(1));
        }
    }
    // Input from nobody.
    let (mut network, end, _other) = raw();
    network.write_all(&key(true)).unwrap();
    assert!(end.next(SOON).is_err());
}

/// A client that ignores what it was offered and keeps typing gets nothing through.
#[tokio::test(flavor = "multi_thread")]
async fn who_may_only_watch_cannot_type() {
    let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let all = Offer::new(vec![Capability::HEVC, Capability::INPUT, Capability::LOCK]);
    let offers = move |_: &_| Some(Rights::WATCH.limit(&all));
    let host = Host::listen_with(local, host_key(), offers).unwrap();
    let address = host.address().unwrap();
    let id = Identity::generate().unwrap().0;
    let seen = Seen::default();
    let (session, _viewing, hands) = client_that_sees(&host, address, &id, seen.clone()).await;
    let (input, output, mut first) = part();
    let end = NetworkEnd::new(input, output).unwrap();
    let live = Live::begin(session, 1_000_000, now, end.nudge());
    let live = live.await.unwrap();
    let relay = task::spawn_blocking(move || live.relay(&end, "me").map(|_| ()));
    let steps = task::spawn_blocking(move || {
        let start = first.wait_for(|m| matches!(m, ToScreen::Start(_)));
        assert!(matches!(start, ToScreen::Start(start) if !start.input));
        for _ in 0..20 {
            hands.key(30, true);
            hands.button(Button::Left, true);
            hands.moved(5.0, 5.0);
            hands.place(0.5, 0.5);
            thread::sleep(Duration::from_millis(10));
        }
        // The picture is not affected.
        first.frame("picture", true);
        seen.wait_for("picture key");
        while let Ok(message) = first.heard.try_recv() {
            assert!(
                !matches!(message, ToScreen::Input(_) | ToScreen::Motion(_)),
                "{message:?}"
            );
        }
        first.say(&ToNetwork::End("enough".into()));
    });
    steps.await.unwrap();
    relay.await.unwrap().unwrap();
}

/// Also if the client does not want to go: it reads nothing and keeps typing.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_client_is_gone_at_once() {
    for polite in [true, false] {
        let (host, address) = host();
        let id = Identity::generate().unwrap().0;
        let offer = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
        let key = host_key().fingerprint();
        let (session, client) = tokio::join!(
            async { host.next().await.unwrap().finish().await },
            connect(address, key, &id, &offer)
        );
        let mut client = client.unwrap();
        let datagrams = client.datagrams.clone();
        let (hands, outbox) = Hands::new();
        tokio::spawn(send(datagrams.clone(), outbox));
        let start = Message::Start { mode: MODE };
        client.sender.send(&start).await.unwrap();

        let (input, output, mut first) = part();
        let end = NetworkEnd::new(input, output).unwrap();
        let live = Live::begin(session.unwrap(), 1_000_000, now, end.nudge());
        let mut live = live.await.unwrap();
        let removed = Arc::new(AtomicBool::new(false));
        let check = removed.clone();
        live.ends_if(move || {
            check
                .load(Ordering::Relaxed)
                .then(|| "this computer was removed".to_owned())
        });
        let relay = task::spawn_blocking(move || live.relay(&end, "me").unwrap().0);
        // Only the polite one reads what it is told. The other one keeps its end open, because
        // closing that would end the session too.
        let mut receiver = client.receiver;
        let (reading, _unread) = if polite {
            let reading = tokio::spawn(async move {
                loop {
                    match receiver.next().await {
                        Ok(Message::Refused { reason }) => return reason,
                        Ok(_) => {}
                        Err(e) => return e.to_string(),
                    }
                }
            });
            (Some(reading), None)
        } else {
            (None, Some(receiver))
        };
        let steps = task::spawn_blocking(move || {
            first.wait_for(|m| matches!(m, ToScreen::Start(_)));
            hands.key(30, true);
            first.wait_for(|m| is_key(m, 30));
            removed.store(true, Ordering::Relaxed);
            let since = Instant::now();
            first.wait_for(|m| matches!(m, ToScreen::Input(Input::ReleaseAll)));
            let mut code = 31;
            loop {
                hands.key(code, true);
                code = 31 + (code + 1) % 20;
                match first.heard.recv_timeout(Duration::from_millis(5)) {
                    Ok(ToScreen::Gone(_)) => break,
                    Ok(message) => assert!(
                        !matches!(message, ToScreen::Input(Input::Key { .. })),
                        "{message:?}"
                    ),
                    Err(_) => assert!(since.elapsed() < Duration::from_secs(1), "still there"),
                }
            }
            assert!(since.elapsed() < Duration::from_secs(1));
            first.say(&ToNetwork::End(String::new()));
        });
        steps.await.unwrap();
        assert!(matches!(relay.await.unwrap(), Ended::Gone(_)));
        if let Some(reading) = reading {
            assert_eq!(reading.await.unwrap(), "this computer was removed");
        }
        assert!(datagrams.end_reason().is_some());
    }
}
