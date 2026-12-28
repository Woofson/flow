//! Keys, buttons and movement over a bad network, up to a pretended desktop.

use std::{
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Host, Offer, connect},
    identity::Identity,
    input::{Controls, Hands, send},
    live::Live,
    view::{Event, Wishes, view},
};
use flow_proto::{
    control::{Capability, Mode, Pointer},
    input::Button,
};
use tokio::{task, time::sleep};

mod network;
mod parts;

use network::bad_network;
use parts::linked;

const LOCAL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const MODE: Mode = Mode {
    width: 1920,
    height: 1080,
    refresh_hz: 60,
};

fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

#[derive(Default)]
struct Desktop {
    keys: Vec<(u16, bool)>,
    /// Where the pointer was at every click.
    clicks: Vec<(u16, u16)>,
    at: (u16, u16),
    moved: (f64, f64),
    wheel: i32,
}

#[derive(Clone, Default)]
struct Pretended(Arc<Mutex<Desktop>>);

impl Controls for Pretended {
    type Error = Infallible;

    fn key(&mut self, code: u16, down: bool) -> Result<(), Infallible> {
        self.0.lock().unwrap().keys.push((code, down));
        Ok(())
    }

    fn button(&mut self, _: Button, down: bool) -> Result<(), Infallible> {
        let mut desktop = self.0.lock().unwrap();
        if down {
            let at = desktop.at;
            desktop.clicks.push(at);
        }
        Ok(())
    }

    fn wheel(&mut self, _: i16, y: i16) -> Result<(), Infallible> {
        self.0.lock().unwrap().wheel += i32::from(y);
        Ok(())
    }

    fn move_to(&mut self, x: u16, y: u16) -> Result<(), Infallible> {
        self.0.lock().unwrap().at = (x, y);
        Ok(())
    }

    fn move_by(&mut self, x: f64, y: f64) -> Result<(), Infallible> {
        let mut desktop = self.0.lock().unwrap();
        desktop.moved.0 += x;
        desktop.moved.1 += y;
        Ok(())
    }
}

/// What the client heard about the host's mouse.
#[derive(Clone, Debug, PartialEq)]
enum Heard {
    Look(Option<Pointer>),
    Held(bool),
}

/// Runs `during` with the client's hands, and returns what the desktop saw and what the
/// client heard.
async fn run<F: Future<Output = ()>>(
    during: impl FnOnce(Hands, Pretended, Arc<AtomicBool>) -> F,
) -> (Desktop, Vec<Heard>) {
    let (host_id, client_id) = [(); 2].map(|()| Identity::generate().unwrap().0).into();
    let offer = Offer::new(vec![Capability::HEVC, Capability::INPUT]);
    let host = Host::listen(LOCAL, host_id.clone(), offer.clone(), |_| true).unwrap();
    let network = bad_network(host.address().unwrap(), 1e7).await;
    let (at_host, at_client) = tokio::join!(
        async { host.next().await.unwrap().finish().await },
        connect(network.address, host_id.fingerprint(), &client_id, &offer)
    );
    let at_client = at_client.unwrap();
    let (hands, outbox) = Hands::new();
    let sending = tokio::spawn(send(at_client.datagrams.clone(), outbox));
    let pointers = Arc::new(Mutex::new(Vec::new()));
    let viewing = tokio::spawn({
        let pointers = pointers.clone();
        async move {
            view(at_client, MODE, now, &Wishes::default(), |event| {
                let heard = match event {
                    Event::Pointer(pointer) => Heard::Look(pointer),
                    Event::Held(held) => Heard::Held(held),
                    _ => return,
                };
                pointers.lock().unwrap().push(heard);
            })
            .await
        }
    });
    let (network_end, screen_end) = linked(now);
    let live = Live::begin(at_host.unwrap(), 1_000_000, now, network_end.nudge())
        .await
        .unwrap();
    let relay = task::spawn_blocking(move || live.relay(&network_end, "").unwrap());
    let mut show = screen_end.next(Duration::from_secs(5)).unwrap().unwrap();
    let desktop = Pretended::default();
    let inputs = show.take_inputs().unwrap();
    let desk = thread::spawn({
        let mut desktop = desktop.clone();
        move || inputs.run(&mut desktop, &AtomicBool::new(false)).unwrap()
    });
    let arrow = Pointer {
        width: 1,
        height: 1,
        hot: (0, 0),
        pixels: vec![255; 4],
    };
    // The first news are the same as what a client believes without any.
    show.mouse().look(None);
    show.mouse().held(false);
    sleep(Duration::from_millis(100)).await;
    show.mouse().look(Some(arrow));
    during(hands, desktop.clone(), network.down).await;
    show.mouse().held(true);
    sleep(Duration::from_millis(300)).await;
    show.end("that was all");
    relay.await.unwrap();
    desk.join().unwrap();
    viewing.await.unwrap();
    let _ = sending.await.unwrap();
    let seen = std::mem::take(&mut *desktop.0.lock().unwrap());
    let pointers = std::mem::take(&mut *pointers.lock().unwrap());
    (seen, pointers)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_network_loses_no_key_and_no_movement() {
    let (desktop, heard) = run(|hands, _, _| async move {
        for step in 0..500_u16 {
            hands.moved(1.5, -0.25);
            hands.key(30 + step % 10, true);
            hands.key(30 + step % 10, false);
            if step % 50 == 0 {
                hands.wheel(0, 120);
            }
            sleep(Duration::from_millis(2)).await;
        }
        sleep(Duration::from_millis(500)).await;
    })
    .await;
    let expected = (0..500).flat_map(|n| [(30 + n % 10, true), (30 + n % 10, false)]);
    assert!(desktop.keys.iter().copied().eq(expected));
    assert_eq!(desktop.moved, (750.0, -125.0));
    assert_eq!(desktop.wheel, 1200);
    assert_eq!(heard.len(), 4, "{heard:?}");
    assert!(heard[..2].contains(&Heard::Look(None)) && heard[..2].contains(&Heard::Held(false)));
    assert!(matches!(heard[2], Heard::Look(Some(_))));
    assert_eq!(heard[3], Heard::Held(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn clicks_land_where_the_user_clicked() {
    let place = |n: u16| f64::from(n) / 100.0;
    let (desktop, _) = run(|hands, _, _| async move {
        for n in 0..100 {
            hands.place(place(n), 1.0);
            hands.button(Button::Left, true);
            hands.button(Button::Left, false);
            sleep(Duration::from_millis(3)).await;
        }
        sleep(Duration::from_millis(500)).await;
    })
    .await;
    let expected = (0..100).map(|n| ((place(n) * 65535.0).round() as u16, 65535));
    assert!(
        desktop.clicks.iter().copied().eq(expected),
        "{:?}",
        desktop.clicks
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_connection_holds_no_key() {
    let (desktop, _) = run(|hands, desktop, down| async move {
        hands.key(17, true);
        sleep(Duration::from_millis(500)).await;
        assert_eq!(desktop.0.lock().unwrap().keys, [(17, true)]);
        down.store(true, Ordering::Relaxed);
        // Long before the connection counts as broken.
        sleep(Duration::from_millis(1800)).await;
        assert_eq!(desktop.0.lock().unwrap().keys, [(17, true), (17, false)]);
        down.store(false, Ordering::Relaxed);
    })
    .await;
    assert_eq!(desktop.keys.len(), 2);
}
