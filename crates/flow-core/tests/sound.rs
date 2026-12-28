//! Sound from a pretended host over a pretended bad network to a pretended speaker.

use std::{
    f64::consts::PI,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use flow_core::{
    connection::{Host, Offer, connect},
    identity::Identity,
    live::Live,
    sound::{Player, RATE, Report, SoundSender},
    view::{Event, Wishes, view},
};
use flow_proto::{
    control::{Capability, Mode},
    sound::Packet,
};
use tokio::{task, time::sleep};

mod network;
mod parts;

use network::bad_network;
use parts::linked;

fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16) % limit
    }
}

struct Run {
    seconds: u64,
    /// How much faster the host's sound card runs.
    host_speed: f64,
    /// Packets lost, of 1000.
    lost: u64,
    /// Every packet takes from 0 to this many microseconds.
    uneven: u64,
    /// Nothing gets through in this time, in milliseconds. It all comes at the end.
    stuck: (u64, u64),
    /// Whether the host plays something at this millisecond.
    plays: fn(u64) -> bool,
}

impl Default for Run {
    fn default() -> Self {
        Self {
            seconds: 20,
            host_speed: 1.0,
            lost: 0,
            uneven: 0,
            stuck: (0, 0),
            plays: |_| true,
        }
    }
}

struct Outcome {
    /// Left ear.
    heard: Vec<f32>,
    /// One for every 10 s.
    reports: Vec<Report>,
    packets: u64,
}

impl Run {
    fn go(&self) -> Outcome {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let sink = sent.clone();
        let mut sender = SoundSender::new(move |p| sink.lock().unwrap().push(p)).unwrap();
        let player = Player::new().unwrap();
        let mut random = Random(7);
        let mut on_the_way: Vec<(u64, Vec<u8>)> = Vec::new();
        let (mut made, mut taken, mut packets) = (0_u64, 0_u64, 0);
        let (mut heard, mut reports) = (Vec::new(), Vec::new());
        for us in (0..self.seconds * 1_000_000).step_by(500) {
            let now = Duration::from_micros(us);
            let due = (now.as_secs_f64() * f64::from(RATE) * self.host_speed) as u64;
            // The sound systems of both sides work with blocks of 256 samples.
            while made + 256 <= due {
                let plays = (self.plays)(us / 1000);
                let block = (made..made + 256).flat_map(|n| {
                    let tone = (2.0 * PI * 440.0 * n as f64 / f64::from(RATE)).sin();
                    [if plays { tone as f32 * 0.5 } else { 0.0 }; 2]
                });
                sender.add(&block.collect::<Vec<_>>(), now).unwrap();
                made += 256;
            }
            for packet in sent.lock().unwrap().drain(..) {
                packets += 1;
                if random.below(1000) < self.lost {
                    continue;
                }
                let mut at = us + 1000 + random.below(self.uneven + 1);
                let (from, to) = (self.stuck.0 * 1000, self.stuck.1 * 1000);
                if (from..to).contains(&at) {
                    at = to;
                }
                on_the_way.push((at, packet));
            }
            for (_, packet) in on_the_way.extract_if(.., |(at, _)| *at <= us) {
                let packet = Packet::parse(&packet).unwrap();
                player.add(&packet, Some(Duration::from_micros(packet.captured)));
            }
            while taken + 256 <= (now.as_secs_f64() * f64::from(RATE)) as u64 {
                let mut block = [0.0; 512];
                player.fill(&mut block, now);
                heard.extend(block.iter().step_by(2));
                taken += 256;
            }
            if us % 10_000_000 == 9_999_500 {
                reports.push(player.report());
            }
        }
        Outcome {
            heard,
            reports,
            packets,
        }
    }
}

/// How loud each part of 5 ms is.
fn loudness(heard: &[f32]) -> Vec<f32> {
    let loud = |part: &[f32]| (part.iter().map(|s| s * s).sum::<f32>() / 240.0).sqrt();
    heard
        .as_chunks::<240>()
        .0
        .iter()
        .map(|part| loud(part))
        .collect()
}

/// The largest step between two samples. A tone of 440 Hz has small ones, a click not.
fn largest_step(heard: &[f32]) -> f32 {
    let steps = heard.windows(2).map(|two| (two[1] - two[0]).abs());
    steps.fold(0.0, f32::max)
}

fn median_ms(report: &Report) -> f64 {
    report.delay.summary().unwrap().median.as_secs_f64() * 1e3
}

#[test]
fn a_good_network_is_quick_and_clean() {
    let outcome = Run::default().go();
    for report in &outcome.reports {
        assert_eq!((report.lost, report.gaps, report.skipped), (0, 0, 0));
        assert!(median_ms(report) < 25.0, "{report}");
    }
    let heard = &outcome.heard[RATE as usize / 5..];
    assert!(loudness(heard).iter().all(|l| (0.33..0.38).contains(l)));
    assert!(largest_step(heard) < 0.035);
}

#[test]
fn single_losses_are_not_heard() {
    let run = Run {
        lost: 20,
        ..Run::default()
    };
    let outcome = run.go();
    let lost: u64 = outcome.reports.iter().map(|r| r.lost).sum();
    // 80 packets are lost. Only two in a row, about 2 of 4000, leave a hole.
    assert!(lost <= 6, "{lost}");
    let quiet = loudness(&outcome.heard[RATE as usize / 5..]);
    let quiet = quiet.iter().filter(|l| **l < 0.2).count();
    assert!(quiet <= 8, "{quiet}");
}

#[test]
fn uneven_clocks_do_not_change_the_delay() {
    // Worse than any real sound card.
    for host_speed in [0.9995, 1.0005] {
        let run = Run {
            seconds: 120,
            host_speed,
            uneven: 3000,
            ..Run::default()
        };
        let reports = run.go().reports;
        let (first, last) = (median_ms(&reports[3]), median_ms(&reports[11]));
        assert!((first - last).abs() < 5.0, "{first} to {last}");
        let gaps: u64 = reports.iter().skip(3).map(|r| r.gaps).sum();
        assert!(gaps <= 3, "{gaps} gaps at {host_speed}");
        assert!(reports.iter().all(|r| r.skipped == 0 && r.lost == 0));
    }
}

#[test]
fn the_delay_grows_with_an_uneven_network_and_no_further() {
    let run = Run {
        seconds: 60,
        uneven: 25_000,
        ..Run::default()
    };
    let reports = run.go().reports;
    let last = &reports[5];
    assert!(median_ms(last) < 60.0, "{last}");
    assert!(last.gaps <= 3, "{last}");
}

#[test]
fn after_a_stuck_network_the_delay_is_short_again() {
    for stuck in [(10_100, 10_180), (10_100, 10_500), (10_100, 13_000)] {
        let run = Run {
            seconds: 40,
            stuck,
            ..Run::default()
        };
        let reports = run.go().reports;
        assert!(median_ms(&reports[3]) < 40.0, "{stuck:?}: {}", reports[3]);
        assert_eq!(reports[3].gaps, 0, "{stuck:?}");
    }
}

#[test]
fn pauses_cost_nothing_and_are_not_gaps() {
    let run = Run {
        // 100 ms of sound every 2 s.
        plays: |ms| ms % 2000 < 100,
        ..Run::default()
    };
    let outcome = run.go();
    assert!(outcome.packets < 10 * 70, "{}", outcome.packets);
    for report in &outcome.reports {
        assert_eq!((report.gaps, report.lost), (0, 0), "{report}");
        assert!(median_ms(report) < 25.0, "{report}");
    }
    let loud = loudness(&outcome.heard);
    let loud = loud.iter().filter(|l| **l > 0.3).count();
    assert!((180..=210).contains(&loud), "{loud}");
}

#[test]
fn sound_that_stops_at_once_is_played_to_its_end() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    let mut sender = SoundSender::new(move |p| sink.lock().unwrap().push(p)).unwrap();
    // Less than the player normally waits for.
    sender.add(&[0.5; 300], Duration::ZERO).unwrap();
    sender.pause(Duration::ZERO).unwrap();
    sender.pause(Duration::ZERO).unwrap();
    let player = Player::new().unwrap();
    let packets = std::mem::take(&mut *sent.lock().unwrap());
    assert!((4..=6).contains(&packets.len()), "{}", packets.len());
    for packet in &packets {
        player.add(&Packet::parse(packet).unwrap(), None);
    }
    let mut out = [0.0; 9600];
    player.fill(&mut out, Duration::ZERO);
    assert!(out.iter().filter(|s| **s > 0.2).count() > 200);
    let report = player.report();
    assert_eq!((report.gaps, report.lost), (0, 0));
}

#[test]
fn muting_is_silent_without_a_click() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = sent.clone();
    let mut sender = SoundSender::new(move |p| sink.lock().unwrap().push(p)).unwrap();
    // A deep tone, the same for both ears.
    let tone = |i: usize| ((i / 2) as f32 * 0.013).sin() * 0.5;
    let samples: Vec<f32> = (0..48_000).map(tone).collect();
    sender.add(&samples, Duration::ZERO).unwrap();
    let player = Player::new().unwrap();
    for packet in std::mem::take(&mut *sent.lock().unwrap()) {
        player.add(&Packet::parse(&packet).unwrap(), None);
    }
    let play = |muted| {
        let mut out = [0.0; 4800];
        player.mute(muted);
        player.fill(&mut out, Duration::ZERO);
        out
    };
    play(false);
    let loud = |out: &[f32]| out.iter().fold(0.0_f32, |most, s| most.max(s.abs())) > 0.4;
    assert!(loud(&play(false)));
    let fading = play(true);
    let jump = |out: &[f32]| {
        let pairs = out.windows(3).map(|w| (w[0] - w[2]).abs());
        pairs.fold(0.0, f32::max)
    };
    assert!(jump(&fading) < 0.02, "{}", jump(&fading));
    assert!(fading[600..].iter().all(|s| *s == 0.0));
    assert!(play(true).iter().all(|s| *s == 0.0));
    let back = play(false);
    assert!(jump(&back) < 0.02, "{}", jump(&back));
    assert!(loud(&back));
}

/// Nothing from the network may make the player panic, or use memory without a limit.
#[test]
fn nonsense_is_survived() {
    let mut random = Random(3);
    let player = Player::new().unwrap();
    let mut out = [0.0; 1024];
    for round in 0..100_000_u64 {
        let number = match random.below(4) {
            0 => random.below(1 << 32) as u32,
            1 => u32::MAX,
            _ => (round / 2) as u32,
        };
        let data: Vec<u8> = (0..1 + random.below(200))
            .map(|_| random.below(256) as u8)
            .collect();
        let packet = Packet {
            number,
            captured: 0,
            last: random.below(9) == 0,
            pieces: vec![&data; 1 + random.below(4) as usize],
        };
        player.add(&packet, Some(Duration::from_micros(random.below(u64::MAX))));
        if round % 3 == 0 {
            let len = random.below(1025) as usize;
            player.fill(&mut out[..len], Duration::from_micros(round));
            assert!(out.iter().all(|s| s.is_finite()));
        }
    }
}

/// Sends a second of sound over a real connection with a bad network, and returns how
/// many different pieces arrived. `None` if the client is not sent any.
async fn over_the_network(client: Vec<Capability>) -> Option<usize> {
    let local = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let (host_id, client_id) = [(); 2].map(|()| Identity::generate().unwrap().0).into();
    let offer = Offer::new(vec![Capability::HEVC, Capability::SOUND]);
    let host = Host::listen(local, host_id.clone(), offer, |_| true).unwrap();
    let network = bad_network(host.address().unwrap(), 1e7).await;
    let offer = Offer::new(client);
    let (at_host, at_client) = tokio::join!(
        async { host.next().await.unwrap().finish().await },
        connect(network.address, host_id.fingerprint(), &client_id, &offer)
    );
    let at_client = at_client.unwrap();
    let pieces = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
    let mode = Mode {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
    };
    let viewing = tokio::spawn({
        let pieces = pieces.clone();
        async move {
            view(at_client, mode, now, &Wishes::default(), |event| {
                if let Event::Sound(packet, _) = event {
                    let numbers = (0..packet.pieces.len()).map(|n| packet.number - n as u32);
                    pieces.lock().unwrap().extend(numbers);
                }
            })
            .await
        }
    });
    let (network_end, screen_end) = linked(now);
    let live = Live::begin(at_host.unwrap(), 1_000_000, now, network_end.nudge())
        .await
        .unwrap();
    let relay = task::spawn_blocking(move || live.relay(&network_end, "").unwrap());
    let show = screen_end.next(Duration::from_secs(5)).unwrap().unwrap();
    let sender = show.sound();
    let plays = sender.is_some();
    if let Some(sender) = sender {
        let mut sender = sender.unwrap();
        for _ in 0..200 {
            sender.add(&[0.25; 480], now()).unwrap();
            sleep(Duration::from_millis(5)).await;
        }
        sleep(Duration::from_millis(300)).await;
    }
    show.end("that was all");
    relay.await.unwrap();
    viewing.await.unwrap();
    if !plays {
        return None;
    }
    let count = pieces.lock().unwrap().len();
    Some(count)
}

#[tokio::test(flavor = "multi_thread")]
async fn sound_gets_through_a_bad_network() {
    let count = over_the_network(vec![Capability::HEVC, Capability::SOUND]).await;
    assert!(count.is_some_and(|count| count >= 190), "{count:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_client_is_sent_no_sound() {
    assert_eq!(over_the_network(vec![Capability::HEVC]).await, None);
}
