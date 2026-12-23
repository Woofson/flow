//! Captures a display, and encodes and records it, the same on every platform.

use std::{
    error::Error,
    fmt,
    path::PathBuf,
    sync::mpsc::{Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    capture::{Capture, CapturedFrame},
    display::DisplayMode,
    encode::Encoder,
    stats,
};

use crate::{
    recording::{Recording, Times},
    say,
};

/// What the command line asks for.
pub struct Options {
    pub mode: DisplayMode,
    pub limit: Option<Duration>,
    pub test_picture: bool,
    pub output: Option<PathBuf>,
    pub bits_per_second: u32,
}

/// What the loop needs to know from the system.
#[derive(Clone, Copy)]
pub struct System {
    /// The clock that the frame times are on.
    pub now: fn() -> Duration,
    pub memory: fn() -> Memory,
}

/// Runs until the time is up or a stop is requested, then reports the times.
/// Without a sink, frames are only captured.
pub fn record<C, E>(
    mut capture: C,
    mut sink: Option<(E, Recording)>,
    options: &Options,
    stopped: &Receiver<()>,
    system: System,
) -> Result<(), Box<dyn Error>>
where
    C: Capture<Error: 'static>,
    E: Encoder<Image = <C::Frame as CapturedFrame>::Image, Error: 'static>,
{
    let now = system.now;
    let start = Instant::now();
    let recording_start = now();
    let mut memory_early = None;
    let mut last: Option<(u64, Duration)> = None;
    let mut times = AllTimes::default();
    let limit = options.limit;
    let long = Duration::from_secs_f64(1.5 / f64::from(options.mode.refresh_hz()));
    while limit.is_none_or(|l| start.elapsed() < l)
        && matches!(stopped.try_recv(), Err(TryRecvError::Empty))
    {
        if memory_early.is_none() && start.elapsed() > Duration::from_secs(5) {
            // On its own thread, because asking the driver can take many frames long.
            memory_early = Some(thread::spawn(system.memory));
        }
        let Some(frame) = capture.next_frame(Duration::from_millis(100))? else {
            continue;
        };
        let taken = now();
        let info = frame.info();
        times.frames += 1;
        match info.presented {
            Some(p) if p <= info.ready => times.capture.add(info.ready - p),
            Some(p) => times.early.add(p - info.ready),
            None => times.untimed += 1,
        }
        let mut dropped_before = 0;
        if let Some((number, ready)) = last.replace((info.number, info.ready)) {
            let interval = info.ready.saturating_sub(ready);
            times.interval.add(interval);
            times.pauses += u64::from(interval > long);
            dropped_before = info.number - number - 1;
        }
        let Some((encoder, recording)) = &mut sink else {
            continue;
        };
        let encoded = encoder.encode(frame.image(), false)?;
        let from = info.presented.map(|p| p.min(info.ready));
        let total = from.and_then(|f| now().checked_sub(f));
        times.copy.add(encoded.import_time);
        times.encode.add(encoded.encode_time);
        if let Some(total) = total {
            times.total.add(total);
        }
        let row = Times {
            frame: info.number,
            start: recording_start,
            presented: info.presented,
            ready: info.ready,
            wait: taken.saturating_sub(info.ready),
            total,
            dropped_before,
        };
        recording.write(&row, &encoded)?;
    }
    let elapsed = start.elapsed();
    let dropped = capture.dropped();
    drop(capture);
    let memory_end = (system.memory)();

    times.report(elapsed, dropped);
    if let Some(early) = memory_early.and_then(|t| t.join().ok()) {
        say(&format!("memory after 5 s: {early}"));
    }
    say(&format!("memory at the end: {memory_end}"));
    if let Some((encoder, recording)) = sink {
        drop(encoder);
        let bytes = recording.bytes;
        recording.finish()?;
        let rate = bytes as f64 * 8.0 / 1e6 / elapsed.as_secs_f64();
        say(&format!("wrote {bytes} bytes, {rate:.1} Mbit/s"));
        if let Some(path) = &options.output {
            // The file is a bare video stream without timestamps, so mpv has to
            // be told the frame rate.
            let (hz, path) = (options.mode.refresh_hz(), path.display());
            say(&format!(
                "play it with: mpv --no-correct-pts --container-fps-override={hz} {path}"
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct AllTimes {
    frames: u64,
    /// Frames for which the desktop gave no timestamp.
    untimed: u64,
    capture: stats::Times,
    /// For frames that we got before the desktop showed them.
    early: stats::Times,
    copy: stats::Times,
    encode: stats::Times,
    total: stats::Times,
    interval: stats::Times,
    /// Times between frames that are longer than 1.5 frames.
    pauses: u64,
}

impl AllTimes {
    fn report(&self, elapsed: Duration, dropped: u64) {
        let (frames, seconds) = (self.frames, elapsed.as_secs_f64());
        let rate = frames as f64 / seconds;
        say(&format!(
            "{frames} frames in {seconds:.1} s, {rate:.1} per second"
        ));
        say(&format!("dropped because they came too late: {dropped}"));
        say(&format!("pauses longer than 1.5 frames: {}", self.pauses));
        if self.untimed > 0 {
            say(&format!("frames without a timestamp: {}", self.untimed));
        }
        let from = match self.early.summary() {
            Some(_) => "captured to encoded",
            None => "shown to encoded",
        };
        for (name, times) in [
            ("capture", &self.capture),
            ("captured before it was shown", &self.early),
            ("copy on the GPU", &self.copy),
            ("encode", &self.encode),
            (from, &self.total),
            ("time between frames", &self.interval),
        ] {
            if let Some(summary) = times.summary() {
                say(&format!("{name}: {summary}"));
            }
        }
    }
}

/// How much memory this program uses, where that is known.
pub struct Memory {
    pub normal_kb: Option<u64>,
    pub graphics_mib: Option<u64>,
}

impl fmt::Display for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let known = |v: Option<u64>| v.map_or("unknown".to_owned(), |v| v.to_string());
        let (normal, graphics) = (known(self.normal_kb), known(self.graphics_mib));
        write!(f, "{normal} kB normal, {graphics} MiB graphics")
    }
}
