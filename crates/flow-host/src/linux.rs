//! The commands on Linux.

use std::{
    error::Error,
    fmt, fs,
    path::PathBuf,
    process::Command,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use flow_core::{
    capture::Capture,
    display::{DisplayBackend, DisplayMode, VirtualDisplay},
    encode::{Encoder, EncoderConfig},
    stats,
};
use flow_encode::nvidia::NvencEncoder;
use flow_platform_linux::{
    capture::ScreenCapture,
    headless::{HeadlessBackend, HeadlessDisplay},
    hyprland::Hyprland,
    now,
    test_picture::TestPicture,
};

use crate::{
    Command as HostCommand, DisplayArgs,
    recording::{Recording, Times},
    say,
};

pub fn run(command: HostCommand) -> Result<(), Box<dyn Error>> {
    // Before the display exists, so that no signal can end us without cleanup.
    let (stop, stopped) = mpsc::channel();
    ctrlc::set_handler(move || {
        let _ = stop.send(());
    })?;
    match command {
        HostCommand::Display(DisplayArgs { mode, seconds }) => {
            let mut display = create_display(mode)?;
            match seconds {
                Some(s) => {
                    let _ = stopped.recv_timeout(Duration::from_secs(s));
                }
                None => stopped.recv()?,
            }
            remove_display(&mut display)
        }
        HostCommand::Capture {
            display: DisplayArgs { mode, seconds },
            test_picture,
            output,
            bitrate,
        } => {
            let mut display = create_display(mode)?;
            let options = CaptureOptions {
                limit: seconds.map(Duration::from_secs),
                test_picture,
                output,
                bits_per_second: bitrate * 1_000_000,
            };
            let result = capture(display.name(), mode, options, &stopped);
            remove_display(&mut display)?;
            result
        }
    }
}

fn create_display(mode: DisplayMode) -> Result<HeadlessDisplay, Box<dyn Error>> {
    let backend = HeadlessBackend::from_env()?;
    for name in backend.remove_leftovers()? {
        say(&format!("removed {name}, left over from an earlier run"));
    }
    let display = backend.create(mode)?;
    say(&format!("created {} at {mode}", display.name()));
    Ok(display)
}

fn remove_display(display: &mut HeadlessDisplay) -> Result<(), Box<dyn Error>> {
    display.remove()?;
    say(&format!("removed {}", display.name()));
    Ok(())
}

struct CaptureOptions {
    limit: Option<Duration>,
    test_picture: bool,
    output: Option<PathBuf>,
    bits_per_second: u32,
}

fn capture(
    display: &str,
    mode: DisplayMode,
    options: CaptureOptions,
    stopped: &Receiver<()>,
) -> Result<(), Box<dyn Error>> {
    let hyprland = Hyprland::from_env()?;
    let mut sink = match &options.output {
        Some(path) => {
            let encoder = NvencEncoder::new(EncoderConfig {
                mode,
                bits_per_second: options.bits_per_second,
            })?;
            Some((encoder, Recording::create(path)?))
        }
        None => None,
    };
    let picture = if options.test_picture {
        Some(TestPicture::show(&hyprland, display)?)
    } else {
        None
    };
    let mut capture = ScreenCapture::start(&hyprland, display)?;

    let start = Instant::now();
    let recording_start = now();
    let mut memory_early = None;
    let mut last: Option<(u64, Duration)> = None;
    let mut times = AllTimes::default();
    let limit = options.limit;
    let long = Duration::from_secs_f64(1.5 / f64::from(mode.refresh_hz()));
    while limit.is_none_or(|l| start.elapsed() < l)
        && matches!(stopped.try_recv(), Err(TryRecvError::Empty))
    {
        if memory_early.is_none() && start.elapsed() > Duration::from_secs(5) {
            // On its own thread, because asking the driver takes many frames long.
            memory_early = Some(thread::spawn(Memory::now));
        }
        let Some(frame) = capture.next_frame(Duration::from_millis(100))? else {
            continue;
        };
        let taken = now();
        times.frames += 1;
        let capture_time = frame.presented.and_then(|p| frame.ready.checked_sub(p));
        match capture_time {
            Some(time) => times.capture.add(time),
            None => times.untimed += 1,
        }
        let mut dropped_before = 0;
        if let Some((number, ready)) = last.replace((frame.number, frame.ready)) {
            let interval = frame.ready.saturating_sub(ready);
            times.interval.add(interval);
            times.pauses += u64::from(interval > long);
            dropped_before = frame.number - number - 1;
        }
        let Some((encoder, recording)) = &mut sink else {
            continue;
        };
        let encoded = encoder.encode(&frame.buffer, false)?;
        let total = frame.presented.and_then(|p| now().checked_sub(p));
        times.copy.add(encoded.import_time);
        times.encode.add(encoded.encode_time);
        if let Some(total) = total {
            times.total.add(total);
        }
        let row = Times {
            frame: frame.number,
            presented: frame.presented.and_then(|p| p.checked_sub(recording_start)),
            capture: capture_time,
            wait: taken.saturating_sub(frame.ready),
            total,
            dropped_before,
        };
        recording.write(&row, &encoded)?;
    }
    let elapsed = start.elapsed();
    let dropped = capture.dropped();
    drop(capture);
    let memory_end = Memory::now();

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
            let (hz, path) = (mode.refresh_hz(), path.display());
            say(&format!(
                "play it with: mpv --no-correct-pts --container-fps-override={hz} {path}"
            ));
        }
    }
    if let Some(picture) = picture {
        say(&format!("test pictures drawn: {}", picture.drawn()));
        picture.finish()?;
    }
    Ok(())
}

#[derive(Default)]
struct AllTimes {
    frames: u64,
    /// Frames for which Hyprland gave no usable timestamp.
    untimed: u64,
    capture: stats::Times,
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
            say(&format!(
                "frames without a usable timestamp: {}",
                self.untimed
            ));
        }
        for (name, times) in [
            ("capture", &self.capture),
            ("copy on the GPU", &self.copy),
            ("encode", &self.encode),
            ("shown to encoded", &self.total),
            ("time between frames", &self.interval),
        ] {
            if let Some(summary) = times.summary() {
                say(&format!("{name}: {summary}"));
            }
        }
    }
}

/// How much memory this program uses, where that is known.
struct Memory {
    normal_kb: Option<u64>,
    graphics_mib: Option<u64>,
}

impl Memory {
    fn now() -> Self {
        Self {
            normal_kb: normal_memory_kb(),
            graphics_mib: graphics_memory_mib(),
        }
    }
}

impl fmt::Display for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let known = |v: Option<u64>| v.map_or("unknown".to_owned(), |v| v.to_string());
        let (normal, graphics) = (known(self.normal_kb), known(self.graphics_mib));
        write!(f, "{normal} kB normal, {graphics} MiB graphics")
    }
}

fn normal_memory_kb() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?;
    line.trim().strip_suffix("kB")?.trim().parse().ok()
}

/// Asks NVIDIA's own tool, which comes with the driver.
fn graphics_memory_mib() -> Option<u64> {
    let query = [
        "--query-compute-apps=pid,used_memory",
        "--format=csv,noheader,nounits",
    ];
    let output = Command::new("nvidia-smi").args(query).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let id = std::process::id().to_string();
    let mut programs = text.lines().filter_map(|l| l.split_once(','));
    let (_, used) = programs.find(|(pid, _)| pid.trim() == id)?;
    used.trim().parse().ok()
}
