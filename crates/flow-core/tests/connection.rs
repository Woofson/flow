//! Hosts and clients that talk to each other on this computer.

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use flow_core::{
    clock::Clock,
    connection::{Error, Host, Offer, Session, connect},
    identity::{Fingerprint, Identity},
};
use flow_proto::{
    assemble::Assembler,
    control::{Capability, Message, Version},
    video::{DEFAULT_PIECE, FrameInfo, HEADER_LEN, Packet, Packetizer, Profile},
};
use tokio::{net::UdpSocket, time};

const LOCAL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

fn identity() -> Identity {
    Identity::generate().unwrap().0
}

fn offer() -> Offer {
    Offer::new(vec![Capability::HEVC])
}

fn listen(identity: &Identity, approved: &[Fingerprint]) -> (Host, SocketAddr) {
    let approved: HashSet<_> = approved.iter().copied().collect();
    let host = Host::listen(LOCAL, identity.clone(), offer(), move |k| {
        approved.contains(k)
    });
    let host = host.unwrap();
    let address = host.address().unwrap();
    (host, address)
}

type Outcome = Result<Session, Error>;

async fn both(host: &Host, client: impl Future<Output = Outcome>) -> (Outcome, Outcome) {
    tokio::join!(async { host.next().await.unwrap().finish().await }, client)
}

#[tokio::test]
async fn an_approved_client_gets_in() {
    let (host_id, client_id) = (identity(), identity());
    let (host, address) = listen(&host_id, &[client_id.fingerprint()]);
    let offer = offer();
    let (at_host, at_client) = both(
        &host,
        connect(address, host_id.fingerprint(), &client_id, &offer),
    )
    .await;
    let (mut at_host, mut at_client) = (at_host.unwrap(), at_client.unwrap());
    assert_eq!(at_host.peer.key, client_id.fingerprint());
    assert_eq!(at_client.peer.key, host_id.fingerprint());
    assert_eq!(at_client.peer.capabilities, [Capability::HEVC]);

    // Messages of any size arrive in order, and the largest video packet fits.
    let hello = |n| Message::Hello {
        version: offer.version,
        capabilities: (0..n).map(Capability).collect(),
    };
    let messages = [hello(256), Message::Ping { sent: 5 }, hello(0), hello(200)];
    for message in &messages {
        at_host.sender.send(message).await.unwrap();
    }
    for message in messages {
        assert_eq!(at_client.receiver.next().await.unwrap(), message);
    }
    assert!(at_host.datagrams.max_len() >= HEADER_LEN + DEFAULT_PIECE);
    let packet = vec![9; HEADER_LEN + DEFAULT_PIECE];
    at_host.datagrams.send(packet.clone()).unwrap();
    assert_eq!(
        at_client.datagrams.receive().await.unwrap().as_ref(),
        packet
    );

    at_client.datagrams.close();
    assert!(matches!(at_host.receiver.next().await, Err(Error::Lost(_))));
}

#[tokio::test]
async fn others_are_turned_away() {
    let (host_id, friend, stranger) = (identity(), identity(), identity());
    let (host, address) = listen(&host_id, &[friend.fingerprint()]);
    let offer = offer();
    let (at_host, at_client) = both(
        &host,
        connect(address, host_id.fingerprint(), &stranger, &offer),
    )
    .await;
    assert!(matches!(at_host, Err(Error::UnknownClient(key)) if key == stranger.fingerprint()));
    assert!(
        matches!(at_client, Err(Error::NotApproved)),
        "{:?}",
        at_client.err()
    );
}

#[tokio::test]
async fn a_removed_client_does_not_get_in_again() {
    let (host_id, client_id) = (identity(), identity());
    let approved = Arc::new(Mutex::new(true));
    let check = approved.clone();
    let host = Host::listen(LOCAL, host_id.clone(), offer(), move |_| {
        *check.lock().unwrap()
    });
    let host = host.unwrap();
    let address = host.address().unwrap();
    let offer = offer();
    let (at_host, at_client) = both(
        &host,
        connect(address, host_id.fingerprint(), &client_id, &offer),
    )
    .await;
    assert!(at_host.is_ok() && at_client.is_ok());
    *approved.lock().unwrap() = false;
    let (at_host, at_client) = both(
        &host,
        connect(address, host_id.fingerprint(), &client_id, &offer),
    )
    .await;
    assert!(matches!(at_host, Err(Error::UnknownClient(_))));
    assert!(matches!(at_client, Err(Error::NotApproved)));
}

#[tokio::test]
async fn a_client_does_not_talk_to_another_host() {
    let (expected, other, client_id) = (identity(), identity(), identity());
    let (host, address) = listen(&other, &[client_id.fingerprint()]);
    let offer = offer();
    let (at_host, at_client) = both(
        &host,
        connect(address, expected.fingerprint(), &client_id, &offer),
    )
    .await;
    assert!(matches!(at_client, Err(Error::WrongHost(key)) if key == other.fingerprint()));
    assert!(at_host.is_err());
}

#[tokio::test]
async fn another_major_version_is_refused_with_a_reason() {
    let (host_id, client_id) = (identity(), identity());
    let (host, address) = listen(&host_id, &[client_id.fingerprint()]);
    let newer = Offer {
        version: Version {
            major: 99,
            minor: 3,
        },
        capabilities: Vec::new(),
    };
    let start = Instant::now();
    let (at_host, at_client) = both(
        &host,
        connect(address, host_id.fingerprint(), &client_id, &newer),
    )
    .await;
    assert!(matches!(
        at_host,
        Err(Error::Version(Version {
            major: 99,
            minor: 3
        }))
    ));
    let reason = "the host runs version 0.1 and the client 99.3";
    assert!(matches!(at_client, Err(Error::Refused(text)) if text == reason));
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "took {:?}",
        start.elapsed()
    );
}

/// Random data and a client that stops halfway must not keep others out.
#[tokio::test]
async fn others_cannot_block_the_host() {
    let (host_id, client_id) = (identity(), identity());
    let (host, address) = listen(&host_id, &[client_id.fingerprint()]);
    let offer = offer();
    let noise = UdpSocket::bind(LOCAL).await.unwrap();
    for n in 0..200_usize {
        let data: Vec<u8> = (0..n * 7).map(|i| (i * 131 + n * 17) as u8).collect();
        noise.send_to(&data, address).await.unwrap();
    }
    // The answers to this client go nowhere, so it never gets further.
    let silent = UdpSocket::bind(LOCAL).await.unwrap();
    let halfway = connect(
        silent.local_addr().unwrap(),
        host_id.fingerprint(),
        &client_id,
        &offer,
    );
    let forward = async {
        let mut data = [0; 2000];
        let (len, _) = silent.recv_from(&mut data).await.unwrap();
        silent.send_to(&data[..len], address).await.unwrap();
        host.next().await.unwrap()
    };
    let stuck = tokio::select! {
        attempt = forward => attempt,
        _ = halfway => panic!("nobody answers, so this cannot end first"),
    };
    let stuck = tokio::spawn(stuck.finish());
    let good = both(
        &host,
        connect(address, host_id.fingerprint(), &client_id, &offer),
    )
    .await;
    assert!(good.0.is_ok() && good.1.is_ok());
    assert!(!stuck.is_finished());
    assert!(matches!(stuck.await.unwrap(), Err(Error::TimedOut)));
}

#[tokio::test]
async fn a_missing_host_is_noticed() {
    let nobody = UdpSocket::bind(LOCAL).await.unwrap().local_addr().unwrap();
    let start = Instant::now();
    let result = connect(nobody, identity().fingerprint(), &identity(), &offer()).await;
    assert!(matches!(result, Err(Error::TimedOut)));
    assert!(start.elapsed() < Duration::from_secs(6));
}

/// A network between host and client that loses 2% of the packets, doubles 1%, and
/// delays each by 5 ms and some by up to 4 ms more, which changes their order. Packets
/// queue up if more than `rate` bytes per second come, and are lost after 100 ms.
async fn bad_network(host: SocketAddr, rate: f64) -> SocketAddr {
    let outside = Arc::new(UdpSocket::bind(LOCAL).await.unwrap());
    let inside = Arc::new(UdpSocket::bind(LOCAL).await.unwrap());
    let address = outside.local_addr().unwrap();
    let client = Arc::new(Mutex::new(None));
    for to_host in [true, false] {
        let (from, to) = if to_host {
            (&outside, &inside)
        } else {
            (&inside, &outside)
        };
        let (from, to, client) = (from.clone(), to.clone(), client.clone());
        tokio::spawn(async move {
            let mut random = 0x9e37_79b9_7f4a_7c15_u64;
            let mut free = time::Instant::now();
            let mut data = [0; 2000];
            while let Ok((len, sender)) = from.recv_from(&mut data).await {
                if to_host {
                    *client.lock().unwrap() = Some(sender);
                }
                let target = if to_host {
                    Some(host)
                } else {
                    *client.lock().unwrap()
                };
                let target = target.expect("the client speaks first");
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                let copies = match (random >> 20) % 100 {
                    0 | 1 => 0,
                    2 => 2,
                    _ => 1,
                };
                let extra = if (random >> 40).is_multiple_of(16) {
                    (random >> 50) % 4000
                } else {
                    0
                };
                let now = time::Instant::now();
                if free > now + Duration::from_millis(100) {
                    continue;
                }
                free = free.max(now) + Duration::from_secs_f64(len as f64 / rate);
                for _ in 0..copies {
                    let (to, data) = (to.clone(), data[..len].to_vec());
                    tokio::spawn(async move {
                        time::sleep_until(free + Duration::from_micros(5000 + extra)).await;
                        let _ = to.send_to(&data, target).await;
                    });
                }
            }
        });
    }
    address
}

fn picture(number: u32) -> Vec<u8> {
    (0..20_000_u32)
        .map(|i| (i.wrapping_mul(number + 3) >> 3) as u8)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn video_survives_a_bad_network() {
    stream(1e9).await;
}

/// 40 Mbit/s for a stream that needs 24.
#[tokio::test(flavor = "multi_thread")]
async fn video_survives_a_bad_and_slow_network() {
    stream(5e6).await;
}

async fn stream(rate: f64) {
    const FRAMES: u32 = 600;
    /// The host's clock is this much ahead.
    const AHEAD: u64 = 1_234_567_890;
    let start = Instant::now();
    let now = move || start.elapsed().as_micros() as u64;

    let (host_id, client_id) = (identity(), identity());
    let (host, address) = listen(&host_id, &[client_id.fingerprint()]);
    let offer = offer();
    let address = bad_network(address, rate).await;
    let (at_host, at_client) = both(
        &host,
        connect(address, host_id.fingerprint(), &client_id, &offer),
    )
    .await;
    let (at_host, at_client) = (at_host.unwrap(), at_client.unwrap());

    let Session {
        mut sender,
        mut receiver,
        datagrams,
        ..
    } = at_host;
    tokio::spawn(async move {
        while let Ok(message) = receiver.next().await {
            let received = now() + AHEAD;
            let Message::Ping { sent } = message else {
                panic!("{message:?}")
            };
            let pong = Message::Pong {
                sent,
                received,
                replied: now() + AHEAD,
            };
            if sender.send(&pong).await.is_err() {
                return;
            }
        }
    });
    tokio::spawn(async move {
        let mut packetizer = Packetizer::default();
        let mut tick = time::interval(Duration::from_micros(8333));
        for number in 0..FRAMES {
            tick.tick().await;
            let info = FrameInfo {
                stream: 1,
                number,
                keyframe: number == 0,
                profile: Profile::Game,
                captured: now() + AHEAD,
            };
            for packet in packetizer
                .split(&info, &picture(number), DEFAULT_PIECE, 20)
                .unwrap()
            {
                datagrams.send(packet).unwrap();
            }
        }
        datagrams.closed().await;
    });

    let Session {
        mut sender,
        mut receiver,
        datagrams,
        ..
    } = at_client;
    let mut assembler = Assembler::new(1, Duration::from_millis(8));
    let mut clock = Clock::default();
    let mut ping = time::interval(Duration::from_millis(100));
    let (mut frames, mut delays) = (0, Vec::new());
    let end = time::Instant::now() + Duration::from_micros(8333) * FRAMES + Duration::from_secs(1);
    loop {
        tokio::select! {
            () = time::sleep_until(end) => break,
            _ = ping.tick() => sender.send(&Message::Ping { sent: now() }).await.unwrap(),
            message = receiver.next() => {
                let Message::Pong { sent, received, replied } = message.unwrap() else { panic!() };
                assert!(clock.add(sent, received, replied, now()));
            }
            datagram = datagrams.receive() => {
                let datagram = datagram.unwrap();
                assembler.add(&Packet::parse(datagram.as_ref()).unwrap(), start.elapsed());
            }
            () = time::sleep(Duration::from_millis(2)) => {}
        }
        while let Some(frame) = assembler.next_frame(start.elapsed()) {
            let done = now() as i64;
            assert!(
                frame.data == picture(frame.info.number),
                "frame {}",
                frame.info.number
            );
            frames += 1;
            if let Some(offset) = clock.offset() {
                delays.push(done + offset.micros - frame.info.captured as i64);
            }
        }
    }
    delays.sort_unstable();
    let rank = |percent| delays[(delays.len() - 1) * percent / 100] as f64 / 1000.0;
    let offset = clock.offset().unwrap();
    let error = offset.micros - AHEAD as i64;
    println!(
        "{rate:e} B/s: {frames} of {FRAMES} frames, delay median {} p95 {} p99 {} max {} ms; clocks compared \
         to {error} us, {} promised",
        rank(50),
        rank(95),
        rank(99),
        rank(100),
        offset.uncertainty
    );
    assert!(frames >= FRAMES * 98 / 100, "{frames} of {FRAMES} frames");
    assert!(error.unsigned_abs() <= offset.uncertainty && error.abs() < 2000);
}
