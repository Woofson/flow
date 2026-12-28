//! The commands on Windows.

use std::{error::Error, io, process::Command, sync::mpsc::Receiver};

use flow_core::{
    capture::Capture,
    display::VirtualDisplay,
    encode::EncoderConfig,
    input::InputThread,
    live::{End, Live, Report, stream},
};
use flow_encode::nvidia::{NvencEncoder, Wish, ask_driver};
use flow_platform_windows::{
    awake::Awake,
    capture::ScreenCapture,
    controls::DesktopControls,
    gpu::Gpu,
    pointer::PointerWatch,
    sound::HostSound,
    system::{graphics_memory_mib, normal_memory_kb, now},
    test_picture::TestPicture,
    virtual_screen::VirtualScreenBackend,
};
pub use flow_platform_windows::{menu, private_files::*, system::host_name, tray};
use flow_proto::control::Capability;

use crate::{
    Command as HostCommand, display, input_failed,
    keys::Keys,
    may_fall_asleep, no_sound,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::{self, serve},
};

/// Besides video, and input unless the user does not want that.
pub const CAPABILITIES: &[Capability] = &[Capability::SOUND];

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
            if args.from_menu {
                tray::leave_terminal();
            }
            avoid_power_saving();
            let stopped = display::stop_signal()?;
            let options = args.options();
            let keys = Keys::new(args.keys.settings)?;
            serve(&options, keys, &stopped, now, |live, stop, report| {
                let _awake = Awake::start().inspect_err(may_fall_asleep);
                let mut display = display::create(&backend, live.mode)?;
                let sound = sound(args.speakers, live);
                let result = show(display.name(), &options, live, stop, report);
                if let Some(sound) = sound {
                    say(&format!("sound: {} samples missed", sound.missed()));
                }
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
    options: &serve::Options,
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
    let picture = if options.test_picture {
        Some(TestPicture::show(screen, options.key_test)?)
    } else {
        None
    };
    let mut capture = ScreenCapture::start(&gpu)?;
    let _control = control(&gpu, options, live)?;
    let end = stream(live, &mut capture, &mut encoder, stop, report)?;
    say(&format!("captured too late: {}", capture.dropped()));
    if let Some(picture) = picture {
        picture.finish()?;
    }
    Ok(end)
}

/// Sends the sound to the client, if it plays any, until the result is dropped.
fn sound(speakers: bool, live: &Live) -> Option<HostSound> {
    let sender = live.sound()?.inspect_err(|e| no_sound(e)).ok()?;
    HostSound::start(sender, speakers, no_sound)
        .inspect_err(|e| no_sound(e))
        .ok()
}

/// Lets the client use the mouse and keyboard, if it can and may, until the result is
/// dropped.
fn control(
    gpu: &Gpu,
    options: &serve::Options,
    live: &mut Live,
) -> Result<Option<(InputThread, PointerWatch)>, Box<dyn Error>> {
    if !options.capabilities.contains(&Capability::INPUT) {
        return Ok(None);
    }
    let Some(inputs) = live.take_inputs() else {
        return Ok(None);
    };
    let controls = DesktopControls::new(gpu);
    let mouse = live.mouse();
    let news = mouse.clone();
    let watch = PointerWatch::start(
        gpu,
        controls.last_move(),
        move |look| mouse.look(look),
        move |held| news.held(held),
    )?;
    let input = InputThread::start(inputs, controls, input_failed)?;
    Ok(Some((input, watch)))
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
        Some(TestPicture::show(screen, false)?)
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
