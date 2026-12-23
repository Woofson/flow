//! The commands on Linux.

use std::{
    error::Error,
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::Receiver,
};

use flow_core::{
    capture::Capture,
    display::VirtualDisplay,
    encode::EncoderConfig,
    live::{End, Live, Report, stream},
};
use flow_encode::nvidia::NvencEncoder;
use flow_platform_linux::{
    capture::ScreenCapture, guard::Guard, headless::HeadlessBackend, hyprland::Hyprland, now,
    test_picture::TestPicture,
};

use crate::{
    Command as HostCommand, display,
    keys::Keys,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::serve,
};

pub fn run(command: HostCommand) -> Result<(), Box<dyn Error>> {
    let backend = HeadlessBackend::from_env()?;
    if let HostCommand::Guard = command {
        return Ok(backend.guard()?);
    }
    let stopped = display::stop_signal()?;
    let mut guard = Command::new(std::env::current_exe()?);
    guard.arg("guard");
    let _guard = Guard::start(guard)?;
    match command {
        HostCommand::Serve(args) => {
            let options = args.options();
            let keys = Keys::new(args.keys.settings)?;
            serve(&options, keys, &stopped, now, |live, stop, report| {
                let mut display = display::create(&backend, live.mode)?;
                let result = show(display.name(), options.test_picture, live, stop, report);
                display::remove(&mut display)?;
                result
            })
        }
        HostCommand::Display(args) => display::hold(&backend, &args, &stopped),
        HostCommand::Capture(args) => {
            let options = args.options();
            let mut display = display::create(&backend, options.mode)?;
            let result = capture(display.name(), &options, &stopped);
            display::remove(&mut display)?;
            result
        }
        _ => unreachable!("main handles the other commands"),
    }
}

fn show(
    display: &str,
    test_picture: bool,
    live: &mut Live,
    stop: &mut dyn FnMut() -> bool,
    report: &mut Report,
) -> Result<End, Box<dyn Error>> {
    let hyprland = Hyprland::from_env()?;
    let mut encoder = NvencEncoder::new(EncoderConfig {
        mode: live.mode,
        bits_per_second: live.bits_per_second(),
    })?;
    let picture = if test_picture {
        Some(TestPicture::show(&hyprland, display)?)
    } else {
        None
    };
    let mut capture = ScreenCapture::start(&hyprland, display)?;
    let end = stream(live, &mut capture, &mut encoder, stop, report)?;
    say(&format!("captured too late: {}", capture.dropped()));
    if let Some(picture) = picture {
        picture.finish()?;
    }
    Ok(end)
}

/// The usual place for settings.
pub fn settings_folder() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).map(PathBuf::from);
    let absolute = |path: &PathBuf| path.is_absolute();
    let folder = set("XDG_CONFIG_HOME").filter(absolute);
    let folder = folder.or_else(|| Some(set("HOME").filter(absolute)?.join(".config")));
    Some(folder?.join("remote-flow"))
}

pub fn create_private_folder(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Creates a file that only its user can read. Fails if it exists.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600).open(path)
}

/// Fails if others can read the file.
pub fn check_private(path: &Path) -> io::Result<()> {
    if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
        let why = "others can read this secret file; allow only its user to";
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    Ok(())
}

fn capture(display: &str, options: &Options, stopped: &Receiver<()>) -> Result<(), Box<dyn Error>> {
    let hyprland = Hyprland::from_env()?;
    let sink = match &options.output {
        Some(path) => {
            let encoder = NvencEncoder::new(EncoderConfig {
                mode: options.mode,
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
    let capture = ScreenCapture::start(&hyprland, display)?;
    let system = System {
        now,
        memory: || Memory {
            normal_kb: normal_memory_kb(),
            graphics_mib: graphics_memory_mib(),
        },
    };
    record(capture, sink, options, stopped, system)?;
    if let Some(picture) = picture {
        say(&format!("test pictures drawn: {}", picture.drawn()));
        picture.finish()?;
    }
    Ok(())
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
