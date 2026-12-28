//! The commands on Linux.

use std::{error::Error, fs, process::Command, sync::mpsc::Receiver};

use flow_core::{
    capture::Capture,
    display::VirtualDisplay,
    encode::EncoderConfig,
    input::InputThread,
    live::{End, Live, Report, stream},
};
use flow_encode::nvidia::NvencEncoder;
use flow_platform_linux::{
    awake::Awake,
    capture::ScreenCapture,
    controls::DesktopControls,
    guard::Guard,
    headless::HeadlessBackend,
    hyprland::Hyprland,
    main_screen::MainScreen,
    now,
    pointer::PointerWatch,
    sound::{HostSound, restore_leftovers},
    test_picture::TestPicture,
};
pub use flow_platform_linux::{host_name, menu, private_files::*, tray};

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
    let backend = HeadlessBackend::from_env()?;
    if let HostCommand::Guard = command {
        let screens = backend.guard();
        restore_leftovers().map_err(|e| -> Box<dyn Error> { e })?;
        return Ok(screens?);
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
                let _awake = Hyprland::from_env()
                    .map_err(Into::into)
                    .and_then(|hyprland| Awake::start(&hyprland))
                    .inspect_err(may_fall_asleep);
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
    options: &serve::Options,
    live: &mut Live,
    stop: &mut dyn FnMut() -> bool,
    report: &mut Report,
) -> Result<End, Box<dyn Error>> {
    let hyprland = Hyprland::from_env()?;
    let mut encoder = NvencEncoder::new(EncoderConfig {
        mode: live.mode,
        bits_per_second: live.bits_per_second(),
    })?;
    let picture = if options.test_picture {
        Some(TestPicture::show(&hyprland, display, options.key_test)?)
    } else {
        None
    };
    let mut capture = ScreenCapture::start(&hyprland, display)?;
    let failed = |e| {
        say(&format!(
            "games may choose the size of another screen, because this one cannot be the main one: {e}"
        ));
    };
    let _main = MainScreen::mark(display, failed)?;
    let _control = control(&hyprland, display, options, live)?;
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
    hyprland: &Hyprland,
    display: &str,
    options: &serve::Options,
    live: &mut Live,
) -> Result<Option<(InputThread, PointerWatch)>, Box<dyn Error>> {
    if !options.capabilities.contains(&Capability::INPUT) {
        return Ok(None);
    }
    let Some(inputs) = live.take_inputs() else {
        return Ok(None);
    };
    let mouse = live.mouse();
    let news = mouse.clone();
    let controls = DesktopControls::new(hyprland, display, move |held| news.held(held))?;
    let input = InputThread::start(inputs, controls, input_failed)?;
    let failed = |e| say(&format!("the pointer cannot be shown: {e}"));
    let watch = PointerWatch::start(hyprland, display, move |p| mouse.look(p), failed)?;
    Ok(Some((input, watch)))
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
        Some(TestPicture::show(&hyprland, display, false)?)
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
