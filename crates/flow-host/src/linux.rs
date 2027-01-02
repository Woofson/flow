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
use flow_encode::card::CardEncoder;
use flow_platform_linux::{
    awake::Awake,
    capture::ScreenCapture,
    clipboard::{Clipboard, Rules},
    controls::DesktopControls,
    graphics::{Card, desktop_card},
    guard::Guard,
    headless::{HeadlessBackend, HeadlessDisplay},
    hyprland::Hyprland,
    keyboard_rule,
    lock::{self, LockWatch},
    main_screen::MainScreen,
    pointer::PointerWatch,
    sound::{HostSound, restore_leftovers},
    test_picture::TestPicture,
};
pub use flow_platform_linux::{
    graphics::graphics, host_name, menu, now, private_files::*, system_details, tray,
    tray::open_link,
};

/// What runs on this computer.
pub fn about() -> flow_proto::control::System {
    flow_proto::control::System {
        kind: flow_proto::control::System::LINUX,
        name: flow_platform_linux::system_name(),
    }
}

/// Whether the desktop is light.
pub fn is_light(_window: &winit::window::Window) -> bool {
    flow_platform_linux::theme::is_light()
}

use flow_proto::control::{Capability, Special};

use crate::{
    Command as HostCommand, display, input_failed, may_fall_asleep,
    network::Network,
    no_clipboard, no_sound,
    record::{Memory, Options, System, record},
    recording::Recording,
    say,
    serve::{self, SHOWN, serve},
};

/// From linux/input-event-codes.h.
const CTRL_ALT_DEL: [u16; 3] = [29, 56, 111];

/// Besides video, and input unless the user does not want that.
pub fn capabilities() -> Vec<Capability> {
    let mut all = vec![
        Capability::SOUND,
        Capability::RESIZE,
        Capability::LIMIT,
        Capability::CTRL_ALT_DEL,
        Capability::CLIPBOARD,
    ];
    if lock::is_installed() {
        all.push(Capability::LOCK);
    }
    all
}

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
            if !args.view_only && !keyboard_rule::is_allowed() {
                say(
                    "clients that may control this computer cannot connect yet, because the host \
                     may not make a virtual keyboard. Run: remote-host allow-keyboard",
                );
            }
            let network = Network::start(now)?;
            serve(&options, network.end(), &stopped, |client, stop| {
                let _awake = Hyprland::from_env()
                    .map_err(Into::into)
                    .and_then(|hyprland| Awake::start(&hyprland))
                    .inspect_err(may_fall_asleep);
                // Before the display, so that it is dropped after it in any case.
                let mut lock = LockWatch::start(
                    &Hyprland::from_env()?,
                    !args.view_only && client.controls,
                    guard.line()?,
                    locked_again,
                )?;
                let mut display = display::create(&backend, client.mode)?;
                let sound = sound(args.speakers, client);
                let copies = clipboard(options.view_only, client);
                let result = show(&mut display, &options, client, &mut lock, stop);
                if let Some(sound) = sound {
                    say(&format!("sound: {} samples missed", sound.missed()));
                }
                drop(copies);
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

/// The mouse, the keyboard and the sound go on when the screen gets another size.
fn show(
    display: &mut HeadlessDisplay,
    options: &serve::Options,
    client: &mut Show,
    lock: &mut LockWatch,
    stop: &mut dyn FnMut() -> bool,
) -> Result<End, Box<dyn Error>> {
    let hyprland = Hyprland::from_env()?;
    let name = display.name().to_owned();
    let card = desktop_card(&hyprland)?;
    let mut encoder = CardEncoder::new(&card, settings(client.mode, client))?;
    say(&format!("encoding with {}", encoder.name()));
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
            for special in client.specials() {
                // The network part should not have passed it on.
                if !options.view_only && client.controls {
                    act(special, client, lock);
                }
            }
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
        if let Some(picture) = picture.take() {
            picture.finish()?;
        }
        let stopped = start.elapsed();
        let screen;
        (encoder, screen) = change(display, &card, encoder, mode, client)?;
        if let Some(screen) = screen {
            client.shows(mode)?;
            let all = start.elapsed();
            say(&format!(
                "changed {name} to {mode} in {} ms: {} to stop, {} for the screen, {} for the encoder",
                all.as_millis(),
                stopped.as_millis(),
                screen.as_millis(),
                all.saturating_sub(stopped + screen).as_millis()
            ));
        }
        picture = test_picture(&hyprland, &name, options)?;
        capture = ScreenCapture::start(&hyprland, &name)?;
        changed = Some(Instant::now());
    }
}

fn act(special: Special, client: &Show, lock: &mut LockWatch) {
    match special {
        Special::Lock => {
            let not = |e| say(&format!("this computer could not be locked: {e}"));
            let done = move |result: Result<(), _>| match result {
                Ok(()) => say("locked this computer for the client"),
                Err(e) => not(e),
            };
            if let Err(e) = lock.lock(done) {
                not(e);
            }
        }
        // Linux does nothing special with them, but a desktop or a program may.
        Special::CtrlAltDel => client.press(&CTRL_ALT_DEL),
    }
}

/// Gives the screen another size, and makes the encoder fit. Also returns how long the
/// screen took, or nothing if both have their old size because it did not work.
fn change(
    display: &mut HeadlessDisplay,
    card: &Card,
    old: CardEncoder,
    mode: DisplayMode,
    client: &Show,
) -> Result<(CardEncoder, Option<Duration>), Box<dyn Error>> {
    let failed = |e: &dyn Error| say(&format!("the screen cannot change to {mode}: {e}"));
    let start = Instant::now();
    if let Err(e) = display.resize(mode) {
        failed(&e);
        return Ok((old, None));
    }
    let screen = start.elapsed();
    match old.resize(settings(mode, client)) {
        Ok(new) => Ok((new, Some(screen))),
        Err(e) => {
            failed(&e);
            display.resize(client.mode)?;
            Ok((CardEncoder::new(card, settings(client.mode, client))?, None))
        }
    }
}

fn settings(mode: DisplayMode, client: &Show) -> EncoderConfig {
    EncoderConfig {
        mode,
        bits_per_second: client.bits_per_second(),
    }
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

/// Lets the client have what is copied here, and the other way round, if it may, until the
/// result is dropped.
fn clipboard(view_only: bool, client: &Show) -> Option<Clipboard> {
    if view_only || !client.copies() {
        return None;
    }
    let hyprland = Hyprland::from_env().inspect_err(|e| no_clipboard(e)).ok()?;
    let rules = Rules {
        before: false,
        // The desktop would allow it even then.
        allowed: Box::new({
            let hyprland = hyprland.clone();
            move || lock::is_open(&hyprland)
        }),
    };
    let news = client.news();
    let changed = move |copied| news.copied(copied);
    let clipboard = Clipboard::start(Some(&hyprland), rules, changed, |e| no_clipboard(&e));
    let clipboard = clipboard.inspect_err(|e| no_clipboard(e)).ok()?;
    client.paste(clipboard.paste());
    Some(clipboard)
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
            let config = EncoderConfig {
                mode: options.mode,
                bits_per_second: options.bits_per_second,
            };
            let encoder = CardEncoder::new(&desktop_card(&hyprland)?, config)?;
            say(&format!("encoding with {}", encoder.name()));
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

/// Most drivers tell it about each open card. NVIDIA's own tool, which comes with the driver,
/// tells it for its cards.
fn graphics_memory_mib() -> Option<u64> {
    if let Some(kib) = flow_platform_linux::graphics::own_memory_kib() {
        return Some(kib / 1024);
    }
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

/// Runs this program with other options, and waits until its window is closed.
pub fn open_window(options: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(options).stdin(std::process::Stdio::null());
    // The host listens to what the icon says there.
    command.stdout(std::process::Stdio::null());
    tray::keep_apart(&mut command);
    let end = command.spawn()?.wait()?;
    end.success()
        .then_some(())
        .ok_or(crate::icon::no_window(&options[0]).into())
}

pub fn prepare_window() {}

/// Copies this text.
pub fn copy(_: &winit::window::Window, text: &str) -> Result<(), Box<dyn Error>> {
    Ok(flow_platform_linux::clipboard::copy(text)?)
}

/// Lets the desktop find the icon of this program for a window.
pub fn known_window(about: winit::window::WindowAttributes) -> winit::window::WindowAttributes {
    use winit::platform::wayland::WindowAttributesExtWayland;
    about.with_name("remote-host", "")
}
