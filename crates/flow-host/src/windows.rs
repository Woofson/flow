//! The commands on Windows.

use std::{error::Error, io, process::Command, sync::mpsc::Receiver};

use flow_core::{display::VirtualDisplay, encode::EncoderConfig};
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
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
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
        HostCommand::Guard => Ok(backend.guard()?),
    }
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
