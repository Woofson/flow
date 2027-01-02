//! A whole video stream over a bad network, with a pretended screen and encoder.

use std::{
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    capture::{Capture, CapturedFrame, FrameInfo},
    clipboard::Sharing,
    connection::{Error, Host, Offer, connect},
    encode::{Encoded, Encoder},
    identity::Identity,
    live::{Live, Report},
    show::{End, stream},
    view::{Event, Trouble, Wishes, view},
};
use flow_proto::{
    clipboard::{Copied, MAX_COPY},
    control::{Capability, HostTimes, Mode, System},
};
use tokio::{task, time};

mod network;
mod parts;

use network::bad_network;
use parts::linked;

const LOCAL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const HZ: u16 = 120;
const MODE: Mode = Mode {
    width: 1920,
    height: 1080,
    refresh_hz: HZ,
};

fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

/// Shows a new picture `HZ` times per second until picture `last`.
struct Screen {
    next: Duration,
    last: u32,
    shown: Arc<AtomicU32>,
    dropped: u64,
}

struct Shown(u32, Duration);

impl CapturedFrame for Shown {
    type Image = u32;

    fn image(&self) -> &u32 {
        &self.0
    }

    fn info(&self) -> FrameInfo {
        FrameInfo {
            number: self.0.into(),
            presented: None,
            ready: self.1,
        }
    }
}

impl Capture for Screen {
    type Frame = Shown;
    type Error = Infallible;

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<Shown>, Infallible> {
        let picture = self.shown.load(Ordering::Relaxed);
        let wait = self.next.saturating_sub(now());
        if picture == self.last || wait > timeout {
            thread::sleep(timeout);
            return Ok(None);
        }
        thread::sleep(wait);
        let ready = self.next;
        self.next += Duration::from_secs(1) / HZ.into();
        self.shown.store(picture + 1, Ordering::Relaxed);
        Ok(Some(Shown(picture + 1, ready)))
    }

    fn dropped(&self) -> u64 {
        self.dropped
    }
}

/// Frames as large as the bitrate allows, and keyframes four times as large. Each one
/// has its own number, the number of the frame it depends on, and its picture.
struct Pretender {
    count: u32,
    picture: u32,
    bits: u32,
    data: Vec<u8>,
}

impl Encoder for Pretender {
    type Image = u32;
    type Error = Infallible;

    fn encode(&mut self, image: &u32, force_key: bool) -> Result<Encoded<'_>, Infallible> {
        self.picture = *image;
        self.repeat(force_key)
    }

    fn repeat(&mut self, force_key: bool) -> Result<Encoded<'_>, Infallible> {
        let key = force_key || self.count == 0;
        self.count += 1;
        let needs = if key { 0 } else { self.count - 1 };
        self.data = [self.count, needs, self.picture]
            .iter()
            .flat_map(|n| n.to_be_bytes())
            .collect();
        let len = self.bits as usize / 8 / usize::from(HZ) * if key { 4 } else { 1 };
        self.data.resize(len.max(12), 7);
        Ok(Encoded {
            data: &self.data,
            key,
            import_time: Duration::ZERO,
            encode_time: Duration::ZERO,
        })
    }

    fn set_bitrate(&mut self, bits: u32) -> Result<(), Infallible> {
        self.bits = bits;
        Ok(())
    }
}

/// What the client saw.
#[derive(Default)]
struct Seen {
    /// The picture, when it arrived, and its delay.
    pictures: Vec<(u32, Duration, Duration)>,
    /// The last frame that was decoded.
    decoded: u32,
    troubles: Vec<Option<Trouble>>,
    name: String,
    rates: Vec<u16>,
    times: Vec<HostTimes>,
    lost: u64,
    system: Option<System>,
}

impl Seen {
    fn event(&mut self, event: Event) {
        let (frame, delay) = match event {
            Event::Started { .. }
            | Event::Pointer(_)
            | Event::Held(_)
            | Event::Covered(_)
            | Event::Sound(..) => return,
            Event::Trouble(trouble) => return self.troubles.push(trouble),
            Event::Name(name) => return self.name = name,
            Event::System(system) => return self.system = Some(system),
            Event::Rate(every) => return self.rates.push(every),
            Event::Numbers(numbers) => {
                self.lost = numbers.lost;
                return self.times.extend(numbers.frames);
            }
            Event::Frame { frame, delay } => (frame, delay),
        };
        let number = |at: usize| u32::from_be_bytes(frame.data[at..at + 4].try_into().unwrap());
        let (count, needs, picture) = (number(0), number(4), number(8));
        assert!(
            needs == 0 || needs == self.decoded,
            "{count} needs {needs}, but the last one was {}",
            self.decoded
        );
        self.decoded = count;
        self.pictures
            .push((picture, now(), delay.unwrap_or_default()));
    }
}

struct Outcome {
    seen: Seen,
    report: Report,
    end: End,
    reason: Error,
}

/// Streams over a network with this many bytes per second, while `during` runs.
async fn run<F: Future<Output = ()>>(
    rate: f64,
    max: u32,
    last: u32,
    during: impl FnOnce(Arc<AtomicBool>, Arc<AtomicU32>) -> F,
) -> Outcome {
    run_with(Arc::default(), rate, max, last, during).await
}

/// How often somebody copies the longest possible text on both sides.
const COPIES: Duration = Duration::from_millis(500);

/// Copies other texts again and again until the other side of the channel is gone.
fn copy_all_the_time(copy: impl Fn(Option<Copied>) + Send + 'static) -> mpsc::Sender<()> {
    let (going, stopped) = mpsc::channel();
    thread::spawn(move || {
        for letter in ["a", "b"].iter().cycle() {
            if stopped.recv_timeout(COPIES) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            copy(Copied::new(letter.repeat(MAX_COPY)));
        }
    });
    going
}

/// The same with a client that has wishes.
async fn run_with<F: Future<Output = ()>>(
    wishes: Arc<Wishes>,
    rate: f64,
    max: u32,
    last: u32,
    during: impl FnOnce(Arc<AtomicBool>, Arc<AtomicU32>) -> F,
) -> Outcome {
    run_and_copy(None, wishes, rate, max, last, during).await
}

/// The same while both sides copy long texts, if there is a counter for those that arrive.
async fn run_and_copy<F: Future<Output = ()>>(
    texts: Option<Arc<AtomicU32>>,
    wishes: Arc<Wishes>,
    rate: f64,
    max: u32,
    last: u32,
    during: impl FnOnce(Arc<AtomicBool>, Arc<AtomicU32>) -> F,
) -> Outcome {
    let (host_id, client_id) = [(); 2].map(|()| Identity::generate().unwrap().0).into();
    let can = [Capability::HEVC, Capability::LIMIT, Capability::CLIPBOARD];
    let offer = Offer::new(can.to_vec());
    let host = Host::listen(LOCAL, host_id.clone(), offer.clone(), |_| true).unwrap();
    let network = bad_network(host.address().unwrap(), rate).await;
    let (at_host, at_client) = tokio::join!(
        async { host.next().await.unwrap().finish().await },
        connect(network.address, host_id.fingerprint(), &client_id, &offer)
    );
    let at_client = at_client.unwrap();
    if let Some(texts) = texts.clone() {
        let sharing = Arc::new(Sharing::new(true));
        sharing.focus(true).unwrap();
        let datagrams = at_client.datagrams.clone();
        tokio::spawn(async move {
            let ours = sharing.clone();
            let _going = copy_all_the_time(move |copied| ours.copied(copied).unwrap());
            let arrived = |_| {
                texts.fetch_add(1, Ordering::Relaxed);
            };
            sharing.run(&datagrams, arrived).await
        });
    }
    let seen = Arc::new(Mutex::new(Seen::default()));
    let client = tokio::spawn({
        let seen = seen.clone();
        async move {
            view(at_client, MODE, now, &wishes, |event| {
                seen.lock().unwrap().event(event);
            })
            .await
        }
    });
    let (network_end, screen_end) = linked(now);
    let live = Live::begin(at_host.unwrap(), max, now, network_end.nudge())
        .await
        .unwrap();
    let system = System {
        kind: 77,
        name: "a system".into(),
    };
    live.introduce("a host", &system);
    let (stop, shown) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU32::new(0)),
    );
    let relay = task::spawn_blocking(move || live.relay(&network_end, "a client").unwrap());
    let video = task::spawn_blocking({
        let (stop, shown) = (stop.clone(), shown.clone());
        move || {
            let show = screen_end.next(Duration::from_secs(5)).unwrap().unwrap();
            assert_eq!(show.name, "a client");
            let going = texts.map(|texts| {
                let news = show.news();
                let paste = move |_| {
                    texts.fetch_add(1, Ordering::Relaxed);
                };
                assert!(show.copies());
                show.paste(paste);
                copy_all_the_time(move |copied| news.copied(copied))
            });
            let mut screen = Screen {
                next: now(),
                last,
                shown,
                dropped: 0,
            };
            let mut encoder = Pretender {
                count: 0,
                picture: 0,
                bits: show.bits_per_second(),
                data: Vec::new(),
            };
            let stopped = || stop.load(Ordering::Relaxed);
            let end = stream(&show, &mut screen, &mut encoder, stopped).unwrap();
            drop(going);
            show.end("that was all");
            end
        }
    });
    during(network.down, shown).await;
    stop.store(true, Ordering::Relaxed);
    let end = video.await.unwrap();
    let (_, report) = relay.await.unwrap();
    let reason = client.await.unwrap();
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    let mut delays: Vec<_> = seen.pictures.iter().map(|p| p.2).collect();
    delays.sort_unstable();
    let rank = |percent| delays[(delays.len() - 1) * percent / 100];
    println!(
        "{:.0} Mbit/s network: sent {} frames, {} of them keyframes, skipped {}, {:.1} to {:.1} \
         Mbit/s; {} arrived, delay median {:?} p95 {:?} p99 {:?} max {:?}",
        rate * 8.0 / 1e6,
        report.frames,
        report.keyframes,
        report.skipped,
        f64::from(report.lowest) / 1e6,
        f64::from(report.last) / 1e6,
        seen.pictures.len(),
        rank(50),
        rank(95),
        rank(99),
        rank(100),
    );
    Outcome {
        seen,
        report,
        end,
        reason,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_client_hears_how_the_host_is_doing() {
    let outcome = run(12.5e6, 10_000_000, u32::MAX, |_, _| {
        time::sleep(Duration::from_millis(2200))
    })
    .await;
    let seen = outcome.seen;
    assert_eq!(seen.name, "a host");
    let system = seen.system.as_ref().unwrap();
    assert_eq!((system.kind, &*system.name), (77, "a system"));
    // Four times, for every frame until then and in order.
    assert!(seen.times.len() > 200, "{}", seen.times.len());
    let in_order = |(at, times): (usize, &HostTimes)| times.number == at as u32;
    assert!(seen.times.iter().enumerate().all(in_order));
    assert!(seen.times.iter().all(|times| times.capture == 0));
    // This network always loses some.
    assert!(seen.lost > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_client_gets_fewer_pictures_and_still_the_last_one() {
    const LAST: u32 = 301;
    let wishes = Arc::new(Wishes::default());
    let slower = Arc::new(Mutex::new(Duration::ZERO));
    let outcome = run_with(wishes.clone(), 1e9, 20_000_000, LAST, |_, shown| {
        let slower = slower.clone();
        async move {
            time::sleep(Duration::from_millis(500)).await;
            wishes.one_of(2);
            *slower.lock().unwrap() = now() + Duration::from_millis(100);
            while shown.load(Ordering::Relaxed) < LAST {
                time::sleep(Duration::from_millis(1)).await;
            }
            time::sleep(Duration::from_millis(300)).await;
            // It asks for keyframes all the time, but gets no more than its share.
            for _ in 0..300 {
                wishes.damaged();
                time::sleep(Duration::from_millis(1)).await;
            }
            // Nonsense is brought into range.
            for every in [0, u16::MAX] {
                wishes.one_of(every);
                time::sleep(Duration::from_millis(100)).await;
            }
        }
    })
    .await;
    let seen = outcome.seen;
    assert_eq!(seen.rates, [2, 1, 8]);
    assert_eq!(seen.pictures.last().unwrap().0, LAST);
    let same = seen.pictures.iter().filter(|p| p.0 == LAST).count();
    assert!((3..=25).contains(&same), "{same}");
    assert!(outcome.report.left_out > 80, "{}", outcome.report.left_out);
    let slower = *slower.lock().unwrap();
    let after = seen.pictures.iter().filter(|p| p.1 > slower);
    let numbers: Vec<_> = after.map(|p| p.0).collect();
    let steps = numbers.windows(2).map(|pair| pair[1] - pair[0]);
    let even = steps.filter(|step| *step == 2).count();
    assert!(even * 10 >= numbers.len() * 8, "{numbers:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_client_knows_when_the_host_is_silent() {
    let outcome = run(12.5e6, 10_000_000, u32::MAX, |down, _| async move {
        // Too short to mention, and then too long.
        for (up, gone) in [(1000, 300), (1000, 2000)] {
            time::sleep(Duration::from_millis(up)).await;
            down.store(true, Ordering::Relaxed);
            time::sleep(Duration::from_millis(gone)).await;
            down.store(false, Ordering::Relaxed);
        }
        // QUIC tries again after longer and longer pauses, up to about as long as the
        // network was gone.
        time::sleep(Duration::from_millis(3000)).await;
    })
    .await;
    let troubles = outcome.seen.troubles;
    assert_eq!(
        troubles.first(),
        Some(&Some(Trouble::Silent)),
        "{troubles:?}"
    );
    assert_eq!(troubles.last(), Some(&None), "{troubles:?}");
    assert!(troubles.len() <= 3, "{troubles:?}");
}

/// The reason and the end of the connection arrive almost together.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_always_learns_why_it_is_turned_away() {
    let (host_id, client_id) = [(); 2].map(|()| Identity::generate().unwrap().0).into();
    let offer = Offer::new(vec![Capability::HEVC]);
    let host = Host::listen(LOCAL, host_id.clone(), offer.clone(), |_| true).unwrap();
    let address = host.address().unwrap();
    for round in 0..300 {
        let (at_host, at_client) = tokio::join!(
            async { host.next().await.unwrap().finish().await },
            connect(address, host_id.fingerprint(), &client_id, &offer)
        );
        let refusal = tokio::spawn(async move { at_host.unwrap().refuse("in use").await });
        let reason = view(at_client.unwrap(), MODE, now, &Wishes::default(), |_| {}).await;
        assert!(
            matches!(&reason, Error::Refused(why) if why == "in use"),
            "round {round}: {reason}"
        );
        refusal.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fast_network_carries_the_full_bitrate() {
    let outcome = run(1e9, 50_000_000, u32::MAX, |_, _| {
        time::sleep(Duration::from_secs(5))
    })
    .await;
    assert!(matches!(outcome.end, End::Stopped));
    assert!(matches!(outcome.reason, Error::Refused(why) if why == "that was all"));
    assert!(outcome.report.last > 40_000_000);
    assert!(outcome.seen.pictures.len() as u64 >= outcome.report.frames * 85 / 100);
}

/// The network has room for the video and for some of the texts.
#[tokio::test(flavor = "multi_thread")]
async fn long_texts_do_not_disturb_the_video() {
    let mut delays = Vec::new();
    for copies in [false, true] {
        let texts = Arc::new(AtomicU32::new(0));
        let counter = copies.then(|| texts.clone());
        let wishes = Arc::default();
        let outcome = run_and_copy(counter, wishes, 12.5e6, 20_000_000, u32::MAX, |_, _| {
            time::sleep(Duration::from_secs(6))
        })
        .await;
        let mut all: Vec<_> = outcome.seen.pictures.iter().map(|p| p.2).collect();
        all.sort_unstable();
        delays.push((all[all.len() / 2], all[all.len() * 95 / 100], all.len()));
        let texts = texts.load(Ordering::Relaxed);
        println!("{texts} long texts arrived");
        assert!(!copies || texts >= 10);
    }
    println!("median, p95 and pictures: {delays:?}");
    let [alone, with_texts] = delays[..] else {
        unreachable!();
    };
    assert!(with_texts.2 * 10 >= alone.2 * 9);
    assert!(with_texts.1 < alone.1 + Duration::from_millis(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_client_can_limit_the_bitrate_before_and_during_the_video() {
    let wishes = Arc::new(Wishes::default());
    wishes.limit(Some(5_000_000));
    let outcome = run_with(
        wishes.clone(),
        1e9,
        50_000_000,
        u32::MAX,
        |_, _| async move {
            time::sleep(Duration::from_secs(1)).await;
            wishes.limit(Some(900_000_000));
            time::sleep(Duration::from_secs(3)).await;
            wishes.limit(Some(20_000_000));
            time::sleep(Duration::from_millis(500)).await;
        },
    )
    .await;
    // It has climbed in between, or 20 would be too high for it to come down to.
    assert_eq!(outcome.report.lowest, 5_000_000);
    assert_eq!(outcome.report.last, 20_000_000);
}

/// The stream could use 100 Mbit/s, but the network has 30.
#[tokio::test(flavor = "multi_thread")]
async fn the_bitrate_follows_a_slow_network_without_a_growing_delay() {
    let outcome = run(30e6 / 8.0, 100_000_000, u32::MAX, |_, _| {
        time::sleep(Duration::from_secs(12))
    })
    .await;
    let pictures = &outcome.seen.pictures;
    assert!(pictures.len() > 12 * 120 * 80 / 100, "{}", pictures.len());
    assert!(outcome.report.last > 5_000_000 && outcome.report.last < 30_000_000);
    let mut last_part: Vec<_> = pictures[pictures.len() / 2..].iter().map(|p| p.2).collect();
    last_part.sort_unstable();
    let p95 = last_part[last_part.len() * 95 / 100];
    assert!(p95 < Duration::from_millis(60), "{p95:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_picture_recovers_after_an_interruption() {
    let up = Arc::new(Mutex::new(Duration::ZERO));
    let outcome = run(1e9, 20_000_000, u32::MAX, |down, _| {
        let up = up.clone();
        async move {
            time::sleep(Duration::from_secs(2)).await;
            down.store(true, Ordering::Relaxed);
            time::sleep(Duration::from_millis(400)).await;
            down.store(false, Ordering::Relaxed);
            *up.lock().unwrap() = now();
            time::sleep(Duration::from_secs(5)).await;
        }
    })
    .await;
    let up = *up.lock().unwrap();
    let after = outcome.seen.pictures.iter().find(|p| p.1 > up).unwrap();
    println!("the picture was back after {:?}", after.1 - up);
    // QUIC tries again after ever longer pauses, so this grows with the interruption.
    assert!(after.1 - up < Duration::from_secs(1));
    let late = |p: &&(u32, Duration, Duration)| p.1 > up + Duration::from_secs(1);
    let slow = outcome.seen.pictures.iter().filter(late).map(|p| p.2);
    assert!(slow.max().unwrap() < Duration::from_millis(100));
    assert!(
        outcome.report.last > 12_000_000,
        "still {}",
        outcome.report.last
    );
}

/// The network fails just when the last picture before a pause is sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_still_picture_is_right_after_its_last_frame_was_lost() {
    const LAST: u32 = 200;
    let up = Arc::new(Mutex::new(Duration::ZERO));
    let outcome = run(1e9, 20_000_000, LAST, |down, shown| {
        let up = up.clone();
        async move {
            while shown.load(Ordering::Relaxed) < LAST - 5 {
                time::sleep(Duration::from_millis(1)).await;
            }
            down.store(true, Ordering::Relaxed);
            time::sleep(Duration::from_millis(200)).await;
            down.store(false, Ordering::Relaxed);
            *up.lock().unwrap() = now();
            time::sleep(Duration::from_secs(2)).await;
        }
    })
    .await;
    let up = *up.lock().unwrap();
    let (picture, arrived, _) = *outcome.seen.pictures.last().unwrap();
    println!("the last picture was right after {:?}", arrived - up);
    assert_eq!(picture, LAST);
    assert!(arrived - up < Duration::from_millis(700));
    assert!(outcome.report.keyframes < 8, "{}", outcome.report.keyframes);
}
