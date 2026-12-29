//! The commands on Linux.

use std::{
    error::Error,
    fs::{self, File},
    io,
    os::fd::AsFd,
    process::Command,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use flow_core::{
    capture::Capture,
    display::{DisplayMode, VirtualDisplay},
    encode::EncoderConfig,
    input::InputThread,
    link::Show,
    show::{End, stream},
};
use flow_encode::nvidia::NvencEncoder;
use flow_platform_linux::{
    awake::Awake,
    capture::ScreenCapture,
    controls::DesktopControls,
    guard::Guard,
    headless::{HeadlessBackend, HeadlessDisplay},
    hyprland::Hyprland,
    lock::LockWatch,
    main_screen::MainScreen,
    pointer::PointerWatch,
    sound::{HostSound, restore_leftovers},
    test_picture::TestPicture,
};
pub use flow_platform_linux::{host_name, menu, now, private_files::*, tray};

use flow_proto::control::Capability;

use crate::{
    Command as HostCommand, display, input_failed, may_fall_asleep,
    network::Network,
    no_sound,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::{self, serve},
};

/// Besides video, and input unless the user does not want that.
pub const CAPABILITIES: &[Capability] = &[Capability::SOUND, Capability::RESIZE];

pub fn run(command: HostCommand) -> Result<(), Box<dyn Error>> {
    let backend = HeadlessBackend::from_env()?;
    if let HostCommand::Guard { .. } = command {
        let screens = backend.guard();
        restore_leftovers().map_err(|e| -> Box<dyn Error> { e })?;
        return Ok(screens?);
    }
    let stopped = display::stop_signal()?;
    let mut guard = Command::new(std::env::current_exe()?);
    guard.arg("guard");
    let guard = Guard::start(guard)?;
    match command {
        HostCommand::Serve(args) => {
            let options = args.options();
            let network = Network::start(now)?;
            serve(&options, network.end(), &stopped, |client, stop| {
                let _awake = Hyprland::from_env()
                    .map_err(Into::into)
                    .and_then(|hyprland| Awake::start(&hyprland))
                    .inspect_err(may_fall_asleep);
                // Before the display, so that it is dropped after it in any case.
                let _lock = LockWatch::start(
                    &Hyprland::from_env()?,
                    !args.view_only,
                    guard.line()?,
                    locked_again,
                )?;
                let mut display = display::create(&backend, client.mode)?;
                let sound = sound(args.speakers, client);
                let result = show(&mut display, &options, client, stop);
                if let Some(sound) = sound {
                    say(&format!("sound: {} samples missed", sound.missed()));
                }
                display::remove(&mut display)?;
                result
            })
            .map(drop)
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

fn locked_again(result: Result<bool, impl std::fmt::Display>) {
    match result {
        Ok(true) => say("locked this computer again"),
        Ok(false) => {}
        Err(e) => say(&format!("THIS COMPUTER MAY NOT BE LOCKED: {e}")),
    }
}

/// Each size is shown for this long, even if the client asks for others all the time.
const SHOWN: Duration = Duration::from_millis(300);

/// The mouse, the keyboard and the sound go on when the screen gets another size.
fn show(
    display: &mut HeadlessDisplay,
    options: &serve::Options,
    client: &mut Show,
    stop: &mut dyn FnMut() -> bool,
) -> Result<End, Box<dyn Error>> {
    let hyprland = Hyprland::from_env()?;
    let name = display.name().to_owned();
    let mut encoder = encoder(client.mode, client)?;
    let mut picture = test_picture(&hyprland, &name, options)?;
    let mut capture = ScreenCapture::start(&hyprland, &name)?;
    let failed = |e| {
        say(&format!(
            "games may choose the size of another screen, because this one cannot be the main one: {e}"
        ));
    };
    let _main = MainScreen::mark(&name, failed)?;
    let _control = control(&hyprland, &name, options, client)?;
    let mut late = 0;
    let mut changed: Option<Instant> = None;
    loop {
        let mut wanted = None;
        let end = stream(client, &mut capture, &mut encoder, || {
            if changed.is_none_or(|at| at.elapsed() > SHOWN) {
                wanted = client.new_size().filter(|mode| *mode != client.mode);
            }
            wanted.is_some() || stop()
        })?;
        let (End::Stopped, Some(mode)) = (&end, wanted) else {
            say(&format!("captured too late: {}", late + capture.dropped()));
            if let Some(picture) = picture {
                picture.finish()?;
            }
            return Ok(end);
        };
        let start = Instant::now();
        late += capture.dropped();
        drop(capture);
        // Two of them in one thread would take the graphics card from each other.
        drop(encoder);
        if let Some(picture) = picture.take() {
            picture.finish()?;
        }
        let stopped = start.elapsed();
        encoder = match change(display, mode, client) {
            Ok((new, screen)) => {
                client.shows(mode)?;
                let all = start.elapsed();
                say(&format!(
                    "changed {name} to {mode} in {} ms: {} to stop, {} for the screen, {} for the encoder",
                    all.as_millis(),
                    stopped.as_millis(),
                    screen.as_millis(),
                    all.saturating_sub(stopped + screen).as_millis()
                ));
                new
            }
            Err(e) => {
                say(&format!("the screen cannot change to {mode}: {e}"));
                self::encoder(client.mode, client)?
            }
        };
        picture = test_picture(&hyprland, &name, options)?;
        capture = ScreenCapture::start(&hyprland, &name)?;
        changed = Some(Instant::now());
    }
}

/// Gives the screen another size, and makes the encoder for that. Also returns how long
/// the screen took. After an error, the screen has its old size again.
fn change(
    display: &mut HeadlessDisplay,
    mode: DisplayMode,
    client: &Show,
) -> Result<(NvencEncoder, Duration), Box<dyn Error>> {
    let start = Instant::now();
    display.resize(mode)?;
    let screen = start.elapsed();
    match encoder(mode, client) {
        Ok(encoder) => Ok((encoder, screen)),
        Err(e) => {
            display.resize(client.mode)?;
            Err(e)
        }
    }
}

fn encoder(mode: DisplayMode, client: &Show) -> Result<NvencEncoder, Box<dyn Error>> {
    let bits_per_second = client.bits_per_second();
    Ok(NvencEncoder::new(EncoderConfig {
        mode,
        bits_per_second,
    })?)
}

fn test_picture(
    hyprland: &Hyprland,
    display: &str,
    options: &serve::Options,
) -> Result<Option<TestPicture>, Box<dyn Error>> {
    let picture = || TestPicture::show(hyprland, display, options.key_test);
    Ok(options.test_picture.then(picture).transpose()?)
}

/// Sends the sound to the client, if it plays any, until the result is dropped.
fn sound(speakers: bool, client: &Show) -> Option<HostSound> {
    let sender = client.sound()?.inspect_err(|e| no_sound(e)).ok()?;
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
    client: &mut Show,
) -> Result<Option<(InputThread, PointerWatch)>, Box<dyn Error>> {
    if options.view_only {
        return Ok(None);
    }
    let Some(inputs) = client.take_inputs() else {
        return Ok(None);
    };
    let mouse = client.news();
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

/// The two pipes to the program that started this one.
pub fn pipes() -> io::Result<(File, File)> {
    let input = io::stdin().as_fd().try_clone_to_owned()?;
    let output = io::stdout().as_fd().try_clone_to_owned()?;
    Ok((input.into(), output.into()))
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
