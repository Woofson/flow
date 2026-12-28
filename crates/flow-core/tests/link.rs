//! The two parts of a host when one of them dies, hangs or talks nonsense.

use std::{
    convert::Infallible,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Error, Host, Offer, Session, connect},
    identity::Identity,
    input::{Controls, Hands, send},
    link::{NetworkEnd, ScreenEnd},
    live::{Ended, Live},
    view::{Wishes, view},
};
use flow_proto::{
    control::{Capability, Mode},
    input::{Button, Input},
    link::{Start, State, ToNetwork, ToScreen},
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
        tokio::spawn(async move { view(at_client, MODE, now, &Wishes::default(), |_| {}).await });
    (at_host.unwrap(), viewing, hands)
}

fn host_key() -> Identity {
    static KEY: OnceLock<Identity> = OnceLock::new();
    KEY.get_or_init(|| Identity::generate().unwrap().0).clone()
}

fn host() -> (Host, SocketAddr) {
    let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let offer = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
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
