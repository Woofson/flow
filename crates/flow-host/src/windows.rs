//! The commands on Windows.

use std::{error::Error, io, process::Command, sync::mpsc::Receiver};

use flow_core::{
    capture::Capture,
    display::VirtualDisplay,
    encode::EncoderConfig,
    live::{End, Live, Report, stream},
};
use flow_encode::nvidia::{NvencEncoder, Wish, ask_driver};
use flow_platform_windows::{
    capture::ScreenCapture,
    gpu::Gpu,
    system::{graphics_memory_mib, normal_memory_kb, now},
    test_picture::TestPicture,
    virtual_screen::VirtualScreenBackend,
};
pub use flow_platform_windows::{private_files::*, system::host_name};
use flow_proto::control::Capability;

use crate::{
    Command as HostCommand, display,
    keys::Keys,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::serve,
};

/// Mouse and keyboard come later.
pub const CAPABILITIES: &[Capability] = &[];

pub fn run(command: HostCommand) -> Result<(), Box<dyn Error>> {
    let backend = VirtualScreenBackend::new(guard_command)?;
    match command {
        HostCommand::Display(args) => {
            let stopped = display::stop_signal()?;
            display::hold(&backend, &args, &stopped)
        }
        HostCommand::Capture(args) => {
            avoid_power_saving();
            let stopped = display::stop_signal()?;
            let options = args.options();
            let mut display = display::create(&backend, options.mode)?;
            let result = capture(display.name(), &options, &stopped);
            display::remove(&mut display)?;
            result
        }
        HostCommand::Serve(args) => {
            avoid_power_saving();
            let stopped = display::stop_signal()?;
            let options = args.options();
            if options.key_test {
                return Err("--key-test does not work on Windows yet".into());
            }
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

/// Without this, it still works, but every frame may take longer to encode.
fn avoid_power_saving() {
    match ask_driver(&[Wish::FullSpeed]) {
        Ok(true) => say("told the NVIDIA driver not to save power during a stream"),
        Ok(false) => {}
        Err(e) => say(&format!("the graphics card may save power: {e}")),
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
