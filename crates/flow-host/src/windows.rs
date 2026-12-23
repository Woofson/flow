//! The commands on Windows.

use std::{
    error::Error,
    fs::{self, File},
    io,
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
use flow_platform_windows::{
    capture::ScreenCapture,
    gpu::Gpu,
    system::{graphics_memory_mib, normal_memory_kb, now},
    test_picture::TestPicture,
    virtual_screen::VirtualScreenBackend,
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
    let backend = VirtualScreenBackend::new(guard_command)?;
    match command {
        HostCommand::Display(args) => {
            let stopped = display::stop_signal()?;
            display::hold(&backend, &args, &stopped)
        }
        HostCommand::Capture(args) => {
            let stopped = display::stop_signal()?;
            let options = args.options();
            let mut display = display::create(&backend, options.mode)?;
            let result = capture(display.name(), &options, &stopped);
            display::remove(&mut display)?;
            result
        }
        HostCommand::Serve(args) => {
            let stopped = display::stop_signal()?;
            let options = args.options();
            let keys = Keys::new(args.keys.settings)?;
            serve(&options, keys, &stopped, now, |live, stop, report| {
                let mut display = display::create(&backend, live.mode)?;
                let result = show(display.name(), options.test_picture, live, stop, report);
                display::remove(&mut display)?;
                result
            })
        }
        HostCommand::Guard => Ok(backend.guard()?),
        _ => unreachable!("main handles the other commands"),
    }
}

fn show(
    screen: &str,
    test_picture: bool,
    live: &mut Live,
    stop: &mut dyn FnMut() -> bool,
    report: &mut Report,
) -> Result<End, Box<dyn Error>> {
    let gpu = Gpu::of_screen(screen)?;
    let config = EncoderConfig {
        mode: live.mode,
        bits_per_second: live.bits_per_second(),
    };
    let mut encoder = NvencEncoder::new(&gpu, config)?;
    let picture = if test_picture {
        Some(TestPicture::show(screen)?)
    } else {
        None
    };
    let mut capture = ScreenCapture::start(&gpu)?;
    let end = stream(live, &mut capture, &mut encoder, stop, report)?;
    say(&format!("captured too late: {}", capture.dropped()));
    if let Some(picture) = picture {
        picture.finish()?;
    }
    Ok(end)
}

/// The usual place for settings. Windows lets only the user and administrators read it,
/// and files in it inherit that.
pub fn settings_folder() -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("APPDATA")?);
    folder.is_absolute().then(|| folder.join("remote-flow"))
}

pub fn create_private_folder(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// Creates a file with the rights of its folder. Fails if it exists.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    File::create_new(path)
}

/// Not checked yet: see `settings_folder` for why the usual place is safe.
pub fn check_private(_: &Path) -> io::Result<()> {
    Ok(())
}

fn guard_command() -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("guard");
    Ok(command)
}

fn capture(screen: &str, options: &Options, stopped: &Receiver<()>) -> Result<(), Box<dyn Error>> {
    let gpu = Gpu::of_screen(screen)?;
    let sink = match &options.output {
        Some(path) => {
            let config = EncoderConfig {
                mode: options.mode,
                bits_per_second: options.bits_per_second,
            };
            Some((NvencEncoder::new(&gpu, config)?, Recording::create(path)?))
        }
        None => None,
    };
    let picture = if options.test_picture {
        Some(TestPicture::show(screen)?)
    } else {
        None
    };
    let capture = ScreenCapture::start(&gpu)?;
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
