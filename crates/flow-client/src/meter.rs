//! The numbers in the overlay: how the stream has been doing in the last seconds.

use std::{
    collections::VecDeque,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use flow_core::stats::{Recent, Summary, Times};
use flow_decode::{Method, Row, Stats, Tone};
use flow_proto::{
    assemble::Frame,
    control::{Capability, Mode, Numbers as HostNumbers},
};

/// Long enough to be steady, short enough to see what a change does.
const PERIOD: Duration = Duration::from_secs(3);

/// The latency budget of the specification, in milliseconds, for 95% of all pictures.
const CAPTURE: f64 = 2.0;
const ENCODE: f64 = 5.0;
const NETWORK: f64 = 2.0;
const DECODE: f64 = 4.0;
const SHOW: f64 = 8.0;
const TOTAL: f64 = 21.0;

/// Pictures that wait to hear from the host, which tells about them twice per second.
const MOST: usize = 2000;
/// Letters in the name of a host.
const LONGEST_NAME: usize = 64;

/// Where the time of one picture went.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    /// From being shown on the host until it arrived, once the clocks are compared.
    pub network: Option<Duration>,
    /// From then until it was decoded.
    pub decode: Duration,
    /// From then until it was drawn.
    pub show: Duration,
}

/// What happened since the last line of the log.
#[derive(Default)]
struct Log {
    arrived: u64,
    shown: u64,
    skipped: u64,
    lost: u64,
    repaired: u64,
    /// From being shown on the host until it was drawn.
    total: Times,
    /// From arriving until it was drawn.
    here: Times,
}

struct Numbers {
    /// Only if somebody wants a log.
    log: Option<Log>,
    about: Option<(Capability, Mode)>,
    /// The host sends one of this many pictures.
    every: u16,
    method: Option<Method>,
    chip: Option<String>,
    name: Option<String>,
    /// From being shown on the host until it arrived.
    to_here: Recent<Duration>,
    /// The parts of that, if the host tells.
    capture: Recent<Duration>,
    encode: Recent<Duration>,
    network: Recent<Duration>,
    /// The number and `to_here` of pictures that the host has not told about yet.
    waiting: VecDeque<(u32, Option<Duration>)>,
    /// The bitrate that the host allows, in bits per second.
    limit: Option<u32>,
    /// Packets that were sent and lost up to the last time, and since then.
    packets_before: (u64, u64),
    packets: Recent<(u64, u64)>,
    decode: Recent<Duration>,
    show: Recent<Duration>,
    total: Recent<Duration>,
    /// Bytes of video.
    received: Recent<usize>,
    /// Pictures that arrived but were never shown, since the start.
    skipped: u64,
    /// Pictures that never arrived, or were useless without those, since the start.
    lost: u64,
    /// Pictures that were complete only because of extra packets, since the start.
    repaired: u64,
    last: Option<u32>,
}

/// Written by the connection and the thread that shows video, and read by the one that
/// paints the overlay.
pub struct Meter {
    host: String,
    /// 0 is off, 1 is small, 2 is full.
    size: AtomicU8,
    numbers: Mutex<Numbers>,
}

impl Meter {
    pub fn new(host: String) -> Self {
        Self {
            host,
            size: AtomicU8::new(0),
            numbers: Mutex::new(Numbers {
                log: None,
                about: None,
                every: 1,
                method: None,
                chip: None,
                name: None,
                to_here: Recent::new(PERIOD),
                capture: Recent::new(PERIOD),
                encode: Recent::new(PERIOD),
                network: Recent::new(PERIOD),
                waiting: VecDeque::new(),
                limit: None,
                packets_before: (0, 0),
                packets: Recent::new(PERIOD),
                decode: Recent::new(PERIOD),
                show: Recent::new(PERIOD),
                total: Recent::new(PERIOD),
                received: Recent::new(PERIOD),
                skipped: 0,
                lost: 0,
                repaired: 0,
                last: None,
            }),
        }
    }

    fn numbers(&self) -> MutexGuard<'_, Numbers> {
        self.numbers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From off to small, to full, and to off again.
    pub fn switch(&self) {
        // Only the thread of the window does this.
        self.size.store((self.size() + 1) % 3, Ordering::Relaxed);
    }

    pub fn size(&self) -> u8 {
        self.size.load(Ordering::Relaxed)
    }

    pub fn started(&self, codec: Capability, mode: Mode) {
        self.numbers().about = Some((codec, mode));
    }

    pub fn one_of(&self, every: u16) {
        self.numbers().every = every.max(1);
    }

    pub fn decodes_with(&self, method: Method) {
        self.numbers().method = Some(method);
    }

    pub fn has_chip(&self, name: &str) {
        self.numbers().chip = Some(name.into());
    }

    /// The graphics chip and how it decodes, once that is known.
    pub fn decoder(&self) -> Option<(String, Method)> {
        let numbers = self.numbers();
        Some((numbers.chip.clone()?, numbers.method?))
    }

    /// The name comes from the network, so only a short and plain one is shown.
    pub fn host_is(&self, name: &str) {
        let plain = name.chars().filter(|c| !c.is_control());
        let name: String = plain.take(LONGEST_NAME).collect();
        let name = name.trim();
        self.numbers().name = (!name.is_empty()).then(|| name.to_owned());
    }

    /// `delay` is the time since this was shown on the host, if that is known.
    pub fn arrived(&self, frame: &Frame, delay: Option<Duration>, now: Duration) {
        let mut numbers = self.numbers();
        numbers.received.add(now, frame.data.len());
        numbers.repaired += u64::from(frame.repaired);
        let number = frame.info.number;
        let missing = |last: u32| number.wrapping_sub(last).wrapping_sub(1);
        let lost = u64::from(numbers.last.map_or(0, missing));
        numbers.lost += lost;
        if let Some(log) = &mut numbers.log {
            log.arrived += 1;
            log.lost += lost;
            log.repaired += u64::from(frame.repaired);
        }
        numbers.last = Some(number);
        if numbers.waiting.len() >= MOST {
            numbers.waiting.pop_front();
        }
        numbers.waiting.push_back((number, delay));
    }

    /// The host has told how it is doing.
    pub fn host_says(&self, host: &HostNumbers, now: Duration) {
        let mut numbers = self.numbers();
        numbers.limit = Some(host.limit);
        let before = numbers.packets_before;
        let new = (
            host.sent.saturating_sub(before.0),
            host.lost.saturating_sub(before.1),
        );
        numbers.packets.add(now, new);
        numbers.packets_before = (host.sent, host.lost);
        for times in &host.frames {
            let mut waiting = numbers.waiting.iter();
            let Some(at) = waiting.position(|(number, _)| *number == times.number) else {
                continue;
            };
            // Both sides are in order, so the ones before are of no use any more.
            let delay = numbers.waiting.drain(..=at).next_back();
            let [capture, encode] =
                [times.capture, times.encode].map(|n| Duration::from_micros(n.into()));
            numbers.capture.add(now, capture);
            numbers.encode.add(now, encode);
            if let Some((_, Some(delay))) = delay {
                let network = delay.saturating_sub(capture + encode);
                numbers.network.add(now, network);
            }
        }
    }

    pub fn skipped(&self) {
        let mut numbers = self.numbers();
        numbers.skipped += 1;
        if let Some(log) = &mut numbers.log {
            log.skipped += 1;
        }
    }

    pub fn shown(&self, shown: Shown, now: Duration) {
        let mut numbers = self.numbers();
        numbers.decode.add(now, shown.decode);
        numbers.show.add(now, shown.show);
        if let Some(log) = &mut numbers.log {
            let here = shown.decode + shown.show;
            log.shown += 1;
            log.here.add(here);
            if let Some(network) = shown.network {
                log.total.add(network + here);
            }
        }
        if let Some(network) = shown.network {
            numbers.to_here.add(now, network);
            let total = network + shown.decode + shown.show;
            numbers.total.add(now, total);
        }
    }

    /// Starts to collect for `log`.
    pub fn start_log(&self) {
        self.numbers().log = Some(Log::default());
    }

    /// What happened since the last call, in one line. Nothing without `start_log`.
    pub fn log(&self) -> Option<String> {
        let log = self.numbers().log.as_mut().map(std::mem::take)?;
        let times = |times: &Times| times.summary().map_or("-".into(), |s| s.to_string());
        Some(format!(
            "{} arrived, {} shown, {} skipped, {} lost, {} repaired; shown on the host to \
             drawn: {}; arrived to drawn: {}",
            log.arrived,
            log.shown,
            log.skipped,
            log.lost,
            log.repaired,
            times(&log.total),
            times(&log.here)
        ))
    }

    /// What the overlay says now. `None` if it is off.
    pub fn stats(&self, now: Duration) -> Option<Stats> {
        let size = self.size();
        if size == 0 {
            return None;
        }
        let mut numbers = self.numbers();
        let period = numbers.received.period(now).as_secs_f64().max(0.1);
        let shown = numbers.decode.all(now).count() as f64 / period;
        let bytes: usize = numbers.received.all(now).sum();
        let speed = bytes as f64 * 8.0 / 1e6 / period;
        let total = numbers.total.summary(now);
        let tone = tone(total, TOTAL);
        if size == 1 {
            let delay = total.map_or("-".into(), |total| format!("{:.1}", ms(total.median)));
            // Always as wide, so that nothing jumps.
            return Some(Stats::Small {
                tone,
                parts: [
                    format!("{shown:>3.0} fps"),
                    format!("{delay:>5} ms"),
                    format!("{speed:>5.1} Mbit/s"),
                ],
            });
        }
        let row = |name, summary, target, strong| Row {
            name,
            typical: written(summary, |s| s.median),
            most: written(summary, |s| s.p95),
            tone: self::tone(summary, target),
            strong,
        };
        let mut rows = Vec::new();
        let mut facts = vec![("Shown", format!("{shown:.0} fps"))];
        if let Some(limit) = numbers.limit {
            let capture = numbers.capture.summary(now);
            rows.push(row("Capture", capture, CAPTURE, false));
            rows.push(row("Encode", numbers.encode.summary(now), ENCODE, false));
            rows.push(row("Network", numbers.network.summary(now), NETWORK, false));
            let limit = f64::from(limit) / 1e6;
            facts.push(("Video", format!("{speed:.1} of {limit:.1} Mbit/s")));
            let packets = numbers.packets.all(now);
            let (sent, lost) = packets.fold((0.0, 0.0), |(sent, lost), new| {
                (sent + new.0 as f64, lost + new.1 as f64)
            });
            let part = lost * 100.0 / f64::max(sent, 1.0);
            facts.push(("Packets lost", format!("{part:.1} %")));
        } else {
            // Hosts before version 0.2 do not tell more.
            let target = CAPTURE + ENCODE + NETWORK;
            let to_here = numbers.to_here.summary(now);
            rows.push(row("Host and network", to_here, target, false));
            facts.push(("Video", format!("{speed:.1} Mbit/s")));
        }
        rows.push(row("Decode", numbers.decode.summary(now), DECODE, false));
        rows.push(row("Show", numbers.show.summary(now), SHOW, false));
        rows.push(row("Total", total, TOTAL, true));
        facts.push(("Skipped since the start", numbers.skipped.to_string()));
        facts.push(("Lost since the start", numbers.lost.to_string()));
        facts.push(("Repaired since the start", numbers.repaired.to_string()));
        let mut labels = Vec::new();
        let mut line = "No video yet".to_owned();
        if let Some((codec, mode)) = numbers.about {
            labels.push(name(codec).to_owned());
            let hz = mode.refresh_hz;
            line = format!("{}x{} at {hz} Hz", mode.width, mode.height);
            if numbers.every > 1 {
                let less = format!("{} of {hz} fps", hz / numbers.every);
                facts.insert(1, ("Host sends", less));
            }
        }
        if let Some(method) = numbers.method {
            labels.push(method.to_string().to_uppercase());
        }
        Some(Stats::Full {
            tone,
            title: numbers.name.as_ref().unwrap_or(&self.host).clone(),
            labels,
            line,
            rows,
            facts,
        })
    }
}

fn name(codec: Capability) -> &'static str {
    match codec {
        Capability::H264 => "H.264",
        Capability::HEVC => "HEVC",
        Capability::HEVC_444 => "HEVC 4:4:4",
        Capability::AV1 => "AV1",
        _ => "Unknown",
    }
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn written(summary: Option<Summary>, which: impl Fn(Summary) -> Duration) -> String {
    summary.map_or("-".into(), |summary| {
        format!("{:.1} ms", ms(which(summary)))
    })
}

/// Green within the target, amber up to twice as much, and then red.
fn tone(summary: Option<Summary>, target: f64) -> Option<Tone> {
    let part = ms(summary?.p95) / target;
    Some(if part <= 1.0 {
        Tone::Success
    } else if part <= 2.0 {
        Tone::Warning
    } else {
        Tone::Danger
    })
}

#[cfg(test)]
mod tests {
    use flow_proto::{
        control::HostTimes,
        video::{FrameInfo, Profile},
    };

    use super::*;

    const fn micros(n: u64) -> Duration {
        Duration::from_micros(n)
    }

    fn frame(number: u32, repaired: bool) -> Frame {
        Frame {
            info: FrameInfo {
                stream: 1,
                number,
                keyframe: false,
                profile: Profile::Game,
                captured: 0,
            },
            data: vec![0; 12_500],
            lost_before: 0,
            repaired,
        }
    }

    #[test]
    fn the_host_tells_where_the_time_went() {
        let meter = Meter::new("10.0.0.1".into());
        (0..2).for_each(|_| meter.switch());
        let full = |now| match meter.stats(now) {
            Some(Stats::Full {
                title, rows, facts, ..
            }) => (title, rows, facts),
            other => panic!("{other:?}"),
        };
        meter.host_is(" \n");
        assert_eq!(full(micros(0)).0, "10.0.0.1");
        meter.host_is("grif\nfon");
        // Close to the point where the numbers wrap around. The host tells about one
        // that never came, and not yet about the last one.
        let first = u32::MAX - 1;
        for (n, delay) in [(0, 9000), (1, 9500), (3, 10_000), (4, 0)] {
            let number = first.wrapping_add(n);
            meter.arrived(&frame(number, false), Some(micros(delay)), micros(1000));
        }
        let frames = (0..4).map(|n| HostTimes {
            number: first.wrapping_add(n),
            capture: 500,
            encode: 7000,
        });
        let host = HostNumbers {
            stream: 1,
            limit: 12_500_000,
            sent: 200,
            lost: 3,
            frames: frames.collect(),
        };
        meter.host_says(&host, micros(2000));
        let (title, rows, facts) = full(micros(2000));
        assert_eq!(title, "griffon");
        let seen: Vec<_> = rows
            .iter()
            .map(|row| (row.name, row.most.as_str()))
            .collect();
        let expected = [
            ("Capture", "0.5 ms"),
            ("Encode", "7.0 ms"),
            ("Network", "2.5 ms"),
        ];
        assert_eq!(seen[..3], expected);
        assert_eq!(rows[2].typical, "2.0 ms");
        assert_eq!(rows[1].tone, Some(Tone::Warning));
        assert!(facts[1].1.ends_with("of 12.5 Mbit/s"));
        assert_eq!((facts[2].1.as_str(), facts[4].1.as_str()), ("1.5 %", "1"));
        // Only new packets count.
        meter.host_says(&host, micros(3_002_000));
        assert_eq!(full(micros(3_002_000)).2[2].1, "0.0 %");
    }

    #[test]
    fn the_log_starts_again_after_each_line() {
        let meter = Meter::new("host".into());
        let arrive = |n, repaired| {
            meter.arrived(&frame(n, repaired), Some(micros(3000)), micros(0));
        };
        arrive(1, false);
        // Nobody has asked for a log yet.
        assert_eq!(meter.log(), None);
        meter.start_log();
        arrive(2, false);
        arrive(5, true);
        meter.skipped();
        let shown = Shown {
            network: Some(micros(3000)),
            decode: micros(2000),
            show: micros(1000),
        };
        meter.shown(shown, micros(0));
        let line = meter.log().unwrap();
        assert!(
            line.starts_with("2 arrived, 1 shown, 1 skipped, 2 lost, 1 repaired; "),
            "{line}"
        );
        assert!(line.contains("host to drawn: median 6.000 ms"), "{line}");
        assert!(line.contains("arrived to drawn: median 3.000 ms"), "{line}");
        let line = meter.log().unwrap();
        assert!(line.starts_with("0 arrived, 0 shown, 0 skipped, 0 lost, 0 repaired; "));
        assert!(line.ends_with("arrived to drawn: -"), "{line}");
    }

    #[test]
    fn the_overlay_says_what_was_measured() {
        let meter = Meter::new("host".into());
        assert_eq!(meter.stats(micros(0)), None);
        meter.switch();
        let Some(Stats::Small { tone, parts }) = meter.stats(micros(0)) else {
            panic!("not small");
        };
        assert_eq!(tone, None);
        assert_eq!(parts, ["  0 fps", "    - ms", "  0.0 Mbit/s"]);

        // 100 pictures per second for 10 s, of which only the last 3 s count.
        for n in 0..1000 {
            let now = micros(n * 10_000);
            // One is lost, and another one repaired.
            let number = (n + u64::from(n >= 5)) as u32;
            meter.arrived(&frame(number, n == 7), Some(micros(3000)), now);
            let shown = Shown {
                network: Some(micros(if n < 500 { 90_000 } else { 3000 })),
                decode: micros(5000),
                show: micros(1000),
            };
            meter.shown(shown, now);
        }
        meter.skipped();
        let now = micros(9_990_000);
        let Some(Stats::Small { tone, parts }) = meter.stats(now) else {
            panic!("not small");
        };
        assert_eq!(tone, Some(Tone::Success));
        assert_eq!(parts, ["100 fps", "  9.0 ms", " 10.0 Mbit/s"]);

        meter.switch();
        meter.started(
            Capability::HEVC,
            Mode {
                width: 1920,
                height: 1080,
                refresh_hz: 100,
            },
        );
        let Some(Stats::Full {
            labels,
            line,
            rows,
            facts,
            ..
        }) = meter.stats(now)
        else {
            panic!("not full");
        };
        assert_eq!(
            (labels, line.as_str()),
            (vec!["HEVC".into()], "1920x1080 at 100 Hz")
        );
        meter.one_of(2);
        let Some(Stats::Full { facts: fewer, .. }) = meter.stats(now) else {
            panic!("not full");
        };
        assert_eq!(fewer[1], ("Host sends", "50 of 100 fps".into()));
        let decode = &rows[1];
        assert_eq!((decode.name, decode.most.as_str()), ("Decode", "5.0 ms"));
        assert_eq!(decode.tone, Some(Tone::Warning));
        assert_eq!(rows[3].typical, "9.0 ms");
        let counts: Vec<_> = facts[2..].iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(counts, ["1", "1", "1"]);

        meter.switch();
        assert_eq!(meter.stats(now), None);
    }
}
