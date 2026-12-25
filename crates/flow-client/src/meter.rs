//! The numbers in the overlay: how the stream has been doing in the last seconds.

use std::{
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

use flow_core::stats::{Recent, Summary};
use flow_decode::{Method, Row, Stats, Tone};
use flow_proto::control::{Capability, Mode};

/// Long enough to be steady, short enough to see what a change does.
const PERIOD: Duration = Duration::from_secs(3);

/// The latency budget of the specification, in milliseconds, for 95% of all pictures.
const TO_HERE: f64 = 9.0;
const DECODE: f64 = 4.0;
const SHOW: f64 = 8.0;
const TOTAL: f64 = 21.0;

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

struct Numbers {
    about: Option<(Capability, Mode)>,
    method: Option<Method>,
    network: Recent<Duration>,
    decode: Recent<Duration>,
    show: Recent<Duration>,
    total: Recent<Duration>,
    /// Bytes of video.
    received: Recent<usize>,
    /// Pictures that arrived but were never shown, since the start.
    skipped: u64,
    /// Pictures that never arrived, since the start.
    lost: u64,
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
                about: None,
                method: None,
                network: Recent::new(PERIOD),
                decode: Recent::new(PERIOD),
                show: Recent::new(PERIOD),
                total: Recent::new(PERIOD),
                received: Recent::new(PERIOD),
                skipped: 0,
                lost: 0,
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

    pub fn decodes_with(&self, method: Method) {
        self.numbers().method = Some(method);
    }

    /// `lost` is how many pictures are missing before this one.
    pub fn arrived(&self, bytes: usize, lost: u32, now: Duration) {
        let mut numbers = self.numbers();
        numbers.received.add(now, bytes);
        numbers.lost += u64::from(lost);
    }

    pub fn skipped(&self) {
        self.numbers().skipped += 1;
    }

    pub fn shown(&self, shown: Shown, now: Duration) {
        let mut numbers = self.numbers();
        numbers.decode.add(now, shown.decode);
        numbers.show.add(now, shown.show);
        if let Some(network) = shown.network {
            numbers.network.add(now, network);
            let total = network + shown.decode + shown.show;
            numbers.total.add(now, total);
        }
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
        let rows = vec![
            row(
                "Host and network",
                numbers.network.summary(now),
                TO_HERE,
                false,
            ),
            row("Decode", numbers.decode.summary(now), DECODE, false),
            row("Show", numbers.show.summary(now), SHOW, false),
            row("Total", total, TOTAL, true),
        ];
        let facts = vec![
            ("Shown", format!("{shown:.0} fps")),
            ("Video", format!("{speed:.1} Mbit/s")),
            ("Skipped since the start", numbers.skipped.to_string()),
            ("Lost since the start", numbers.lost.to_string()),
        ];
        let mut labels = Vec::new();
        let mut line = "No video yet".to_owned();
        if let Some((codec, mode)) = numbers.about {
            labels.push(name(codec).to_owned());
            line = format!("{}x{} at {} Hz", mode.width, mode.height, mode.refresh_hz);
        }
        if let Some(method) = numbers.method {
            labels.push(method.to_string().to_uppercase());
        }
        Some(Stats::Full {
            tone,
            title: self.host.clone(),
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
    use super::*;

    const fn micros(n: u64) -> Duration {
        Duration::from_micros(n)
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
            meter.arrived(12_500, u32::from(n == 5), now);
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
        let decode = &rows[1];
        assert_eq!((decode.name, decode.most.as_str()), ("Decode", "5.0 ms"));
        assert_eq!(decode.tone, Some(Tone::Warning));
        assert_eq!(rows[3].typical, "9.0 ms");
        assert_eq!((facts[2].1.as_str(), facts[3].1.as_str()), ("1", "1"));

        meter.switch();
        assert_eq!(meter.stats(now), None);
    }
}
